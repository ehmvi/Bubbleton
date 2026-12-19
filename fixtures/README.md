# Optional test data

Nothing in this folder except this file is part of the repository. Tests that need a file
from here print `skipped: ... is missing` and pass when it is not there.

## `plugins/`

Real plugins for the hosting and scanning tests:

| Folder | Used |
| --- | --- |
| `plugins/zam-plugins` | `lib/vst/ZamComp-vst.so`, `lib/vst3/ZamComp.vst3` and the other Zam plugins |
| `plugins/dexed` | `lib/vst3/Dexed.vst3` (an instrument, for MIDI tracks) |
| `plugins/dragonfly-reverb` | `lib/vst3/Dragonfly*.vst3` |
| `plugins/wolf-shaper` | `lib/vst/wolf-shaper-vst.so` |

Each folder is the install prefix of the package (the plugins are under `lib/vst` and
`lib/vst3`). With Nix, `tools/fetch-test-plugins.sh` creates the four links.
