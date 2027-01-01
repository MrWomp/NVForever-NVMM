# Reference model refresh

[documented: https://geckwiki.com/index.php/Update3D] Fallout New Vegas NVSE
Update3D takes a calling reference, no arguments and returns nothing. It updates
models and textures and reevaluates NPC inventory. The player is excluded by
default (AlternateUpdate3D defaults off, https://geckwiki.com/index.php/NVSE_Config_Options).
No original-game probe of this command is claimed. Update3DAlt return probes
do not establish Update3D behavior.

[design] Use the existing bounded queue shared with QueueRef3D and the settled
DeferRefUpdate3D requests. At the next frame each live owner may replace its
own model once, including when its path did not change. Re-read equipment from
simulation without changing inventory or selecting a new weapon. Native item
selection parity is unverified. Do not reset the player or revive unloaded
references. Reuse the normal world, resident, script-enabled and created
model builders. Reference overrides precede destruction and base model edits.
Keep the previous visual on failed preparation. Only successful replacements
expire file-backed mirror edits for that reference. Entity bindings and root
renames die with their entities (nif-held-node-lifetime.md and
nif-script-root-renames.md). Preserve cold writes awaiting first publication.
No renderer requests are saved. GPU and original-game parity remain untested.
