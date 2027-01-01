//! Scripts' edits of the plugins' forms (weapons, ammo, armor and so on): they last until
//! the game is closed and are in no save [documented: Category: Savebaked Functions;
//! docs/spec-notes/ext-save.md §1]. [`Game::take_session`] hands them over within a process.
//! A load during play starts a new process, which is given them here (#11202).
//!
//! The original loads a save in the game that is running: changed fields stay, and
//! GetGameRestarted does not come true again [documented: ext-save.md §1]. Here it does,
//! only because the load starts a process, so a mod's block under it runs again and one
//! that multiplies a weapon's damage would multiply the carried value at every load. The
//! original's result is the carried value itself. So a run in which it came true, the Script Runner's
//! restart files and the start menu's frames leave the carried fields as they were before
//! that run ([`Game::close_run`], [`Game::keep_carried_edits`]) [design, #11202].
//!
//! GetGameLoaded is true after a load in the original too, and in the new process in the
//! same run: what a mod sets under it for the loaded save stays ([`Game::note_game_loaded`]).

use crate::game::Game;
use fnv_script::vm::XVal;
use fnv_sim::FormId;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The edits of the loaded plugins' forms: no form made while the game runs, no array (both
/// belong to the old game), and no combat style, whose edits end at a load
/// (docs/spec-notes/combat-style-session.md).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FormEdits {
    /// `Game::field_overrides`, by form and field.
    fields: BTreeMap<FormId, BTreeMap<String, XVal>>,
    /// Ammo effect lists (AddAmmoEffect, RemoveAmmoEffect).
    ammo_effects: BTreeMap<FormId, Vec<FormId>>,
    /// `OtherState::acbs_flags`, `OtherState::power_armor` and `Game::playable_overrides`,
    /// which go with fields of the same forms.
    acbs_flags: BTreeMap<FormId, u32>,
    power_armor: BTreeMap<FormId, bool>,
    playable: BTreeMap<FormId, bool>,
}

impl FormEdits {
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// How many edits there are.
    pub fn len(&self) -> usize {
        self.fields.values().map(BTreeMap::len).sum::<usize>()
            + self.ammo_effects.len()
            + self.acbs_flags.len()
            + self.power_armor.len()
            + self.playable.len()
    }

    /// Only the edits `of` has too, with the values here.
    fn only(mut self, of: &FormEdits) -> FormEdits {
        self.fields.retain(|form, fields| {
            let Some(kept) = of.fields.get(form) else { return false };
            fields.retain(|key, _| kept.contains_key(key));
            true
        });
        self.ammo_effects.retain(|id, _| of.ammo_effects.contains_key(id));
        self.acbs_flags.retain(|id, _| of.acbs_flags.contains_key(id));
        self.power_armor.retain(|id, _| of.power_armor.contains_key(id));
        self.playable.retain(|id, _| of.playable.contains_key(id));
        self
    }
}

impl Game<'_> {
    /// The edits as they stand now.
    pub fn form_edits(&self) -> FormEdits {
        let known = |id: &FormId| self.data.sigs.contains_key(id);
        let mut out = FormEdits::default();
        for ((form, key), val) in self.field_overrides.iter() {
            let kept = self.data.sigs.get(form).is_some_and(|sig| sig != b"CSTY")
                && !matches!(val, XVal::Array(_))
                && !matches!(val, XVal::Ref(id) if (*id >> 24) == 0xFF);
            if kept {
                out.fields.entry(*form).or_default().insert(key.clone(), val.clone());
            }
        }
        out.ammo_effects = self.other.jip7.ammo_effects.iter()
            .filter(|(id, _)| self.data.sig(**id) == Some(*b"AMMO"))
            .map(|(&id, list)| (id, list.iter().copied().filter(|&e| self.data.sig(e) == Some(*b"AMEF")).collect()))
            .collect();
        out.acbs_flags = self.other.acbs_flags.iter().filter(|(id, _)| known(id)).map(|(&id, &v)| (id, v)).collect();
        out.power_armor = self.other.power_armor.iter().filter(|(id, _)| known(id)).map(|(&id, &v)| (id, v)).collect();
        out.playable = self.playable_overrides.iter().filter(|(id, _)| known(id)).map(|(&id, &v)| (id, v)).collect();
        out
    }

    /// Make `edits` again, over what this game has.
    pub fn put_form_edits(&mut self, edits: FormEdits) {
        self.other.acbs_flags.extend(edits.acbs_flags);
        self.actor_flags_gen += 1;
        self.other.power_armor.extend(edits.power_armor);
        for (form, fields) in edits.fields {
            for (key, val) in fields {
                self.put_field_edit(form, key, val);
            }
        }
        for (id, list) in edits.ammo_effects {
            self.set_ammo_effects(id, list);
        }
        for (form, playable) in edits.playable {
            self.note_ammo_change(form);
            self.playable_overrides.insert(form, playable);
            self.world.mutate_item_override(form, |ov| ov.non_playable = Some(!playable));
        }
    }

    fn put_field_edit(&mut self, form: FormId, key: String, val: XVal) {
        match (key.as_str(), &val) {
            ("ACBS/flags", XVal::Num(x)) if x.is_finite() => {
                self.other.acbs_flags.insert(form, *x as u32);
                self.field_overrides.insert((form, key), val);
            }
            ("BMDT/general_flags", XVal::Num(x)) if x.is_finite() && self.is_armo(form) => {
                self.set_armo_general_flags(form, (x.max(0.0) as u32 & 0xFF) as u8);
            }
            ("BMDT/biped_flags", XVal::Num(x)) if x.is_finite() && self.is_armo(form) => {
                self.set_armo_slots(form, x.max(0.0) as u32);
            }
            _ => {
                if key == "DNAM/flags1" && self.data.sig(form) == Some(*b"WEAP") {
                    if let XVal::Num(x) = val {
                        if x.is_finite() {
                            let non_playable = (x as u64 & (1 << 7)) != 0;
                            self.world.mutate_item_override(form, |ov| ov.non_playable = Some(non_playable));
                        }
                    }
                }
                if let Some((sub, path)) = key.split_once('/') {
                    self.sync_item_field_override(form, sub, path, &val);
                }
                self.field_overrides.insert((form, key), val);
            }
        }
    }

    /// Take over the edits of the process before this one (module notes).
    pub fn carry_form_edits(&mut self, mut edits: FormEdits) {
        edits.fields.retain(|form, _| self.data.sigs.contains_key(form));
        self.put_form_edits(edits.clone());
        self.carried_edits = edits;
    }

    /// GetGameRestarted (`restarted`) or GetGameLoaded came true in the run that is open.
    ///
    /// - GetGameRestarted: what the carried fields hold now stays, whatever the run sets
    ///   from here on ([`Game::put_back_carried`]).
    /// - GetGameLoaded: that ends here, so a block under it, or under `GetGameRestarted ||
    ///   GetGameLoaded`, sets its fields for good.
    /// - Both in one statement, in either order: a classic `if` asks both, and the original
    ///   runs the block after a load for GetGameLoaded alone. So nothing is held.
    pub(crate) fn note_game_loaded(&mut self, restarted: bool) {
        if !restarted {
            self.put_back_carried();
            self.loaded_at = Some(self.run_steps);
        } else if self.loaded_at != Some(self.run_steps) && !self.carried_edits.is_empty() && self.carried_before.is_none() {
            self.carried_before = Some(self.form_edits().only(&self.carried_edits));
        }
    }

    /// That run is over, or GetGameLoaded came true in it.
    pub(crate) fn put_back_carried(&mut self) {
        self.loaded_at = None;
        if let Some(before) = self.carried_before.take() {
            if self.form_edits().only(&before) != before {
                self.put_form_edits(before);
            }
        }
    }

    /// Run `f`, the setup a start of the game does, with the carried fields left as they
    /// are (module notes).
    pub(crate) fn keep_carried_edits<T>(&mut self, f: impl FnOnce(&mut Self) -> T) -> T {
        let before = (!self.carried_edits.is_empty()).then(|| self.form_edits().only(&self.carried_edits));
        let out = f(self);
        if let Some(before) = before {
            self.carried_before = Some(before);
            self.put_back_carried();
        }
        out
    }
}
