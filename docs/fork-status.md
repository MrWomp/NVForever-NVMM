# About the NVMM fork

This page is for testers and contributors who land on
[MrWomp/NVForever-NVMM](https://github.com/MrWomp/NVForever-NVMM). It is fork-only: it is not
part of upstream and is never sent in a pull request.

**Live status is not here.** It is
[upstream issue #8250](https://github.com/LootJunkieAzza/NVForever/issues/8250), which is
edited as work lands. Anything below that can go stale is marked as a snapshot.

## What the fork is for

- The fork holds the launcher's mod manager work by MrWomp: the Mods page (a Mod Organizer
  2 style manager), Code Mods, and the Profiler channel, as branches that become pull requests
  to upstream. [observed: the open pull requests listed on #8250, 2026-12-19]
- `NVMM`, the fork's default branch, only follows upstream's `main`. [observed 2026-12-19: it
  had no commits of its own]
- Work happens on feature branches (`claude/*`, `mm/*`); each becomes a pull request against
  `LootJunkieAzza/NVForever`. Issues are off on the fork, so bugs and ideas go to the
  upstream issues. [observed]
- Clean room and no game data, as in upstream: see [LEGAL.md](../LEGAL.md) and
  [CLAUDE.md](../CLAUDE.md).

## Where things are tracked

| Question | Where |
|---|---|
| What is open, in what order, and what done looks like | [#8250](https://github.com/LootJunkieAzza/NVForever/issues/8250) (plan, rules, "Done when" list) |
| How far the Mods page is from Mod Organizer 2 | [#7235](https://github.com/LootJunkieAzza/NVForever/issues/7235) (umbrella, per-milestone boxes) |
| The Profiler channel (Tracy captures from the launcher) | [#8602](https://github.com/LootJunkieAzza/NVForever/issues/8602) |
| How each system stands in the engine | [status.md](status.md) |

## The parts of #8250, by name

The names stay put when the numbering changes. [observed on #8250, 2026-12-19]

- **Profiler channel**: a launcher channel that records bounded Tracy traces of Benchmark
  scenes and saves. It is the top priority on #8250.
- **Code Mods integration**: the storefront, sources and pictures/tags for mods that carry
  code, plus choosing a release this build can run and rolling back safely.
- **Mod manager phases** (#7235): Mod Organizer 2 parity for the Mods page, by milestone.
- **Themes**: custom launcher themes, in phases (#6949).
- **Packaging**: the Linux AppImage (#7012).
- **Hardening and fixes**: the small reliability fixes and the open crash line.
- **Left for others**: work the plan names but leaves to other contributors.

## The mod manager is not finished

The launcher's own mod manager is still being built. An agreed design for a warning on the
Mods page, which suggests Mod Organizer 2 on Windows and Fallout Linux Manager (FOLM) on
Linux, exists as a handoff spec for jojokengly to land; it is **not built yet**. [observed:
no such modal in the code on 2026-12-19] It comes off when #7235 is complete. Until it ships,
read the Mods page as unfinished.

## Snapshot, 2026-12-19

This part is a dated copy; trust #8250 over it.

- Open pull requests by MrWomp on upstream: 15, of which 4 are drafts (#8886, #8731, #7406,
  #7012). The Profiler channel runs as four stacked pull requests (#8850, #8863, #8871,
  #8886); the Code Mods work as #8683, #8685, #8690, #8704, #8769, #8695 and #8731; the rest
  are #8256, #7430, #7406 and #7012. [observed via `gh pr list`, 2026-12-19]
