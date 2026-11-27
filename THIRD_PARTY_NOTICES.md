# Third-party notices

Vectrex Studio has two licenses, by directory. Everything outside `ide/` (the VPy
compiler and build tools, the language server, the VS Code extension) is under
the MIT License ([LICENSE](LICENSE)). `ide/`, the app, is under the GNU GPL v3.0
or later ([ide/LICENSE](ide/LICENSE)), because the emulator it ships is GPL-3.0.
Files in `ide/` written solely by Daniel Ferrer and not derived from JSVecX are
also available under MIT.

The components below keep their own licenses, **whatever directory they are
in**. Some are copyleft (GPL), and some are copyrighted material with no license
at all.

## Emulator

| component | where | copyright | license |
|---|---|---|---|
| **JSVecX**, a JavaScript port of **VecX** | `ide/frontend/public/jsvecx_deploy/*.js`, `ide/frontend/src/generated/jsvecx/vecx_full.js` | © 2010–2019 raz0red; VecX by Valavan Manohararajah; the AY-3-8910 code is based on work by Ville Hallik, Michael Cuddy, Tatsuyuki Satoh, Fabrice Frances and Nicola Salmoria | **GNU GPL v3.0** ([raz0red/jsvecx](https://github.com/raz0red/jsvecx)) |
| Files that mirror or port JSVecX | `ide/frontend/src/emulator/hardware/{Via6522,Beam,Canvas,Psg}.ts`, `ide/frontend/src/emulator/cpu/M6809.ts`, `ide/frontend/public/ay8910-worklet.js` | as above, plus our changes | derivative works of JSVecX: **GNU GPL v3**, not MIT |
| **jQuery** 3.4.1 | `ide/frontend/public/jsvecx_deploy/jquery-min.js` | © JS Foundation and other contributors | MIT |
| Rust 6809 emulator (compiled) | `ide/frontend/public/emulator_v2/` | ours | MIT. Its structure follows **Vectrexy** by Antonio Maiorano. |

## PiTrex SDK copy (`ide/electron/resources/pitrex-sdk/`)

From <https://github.com/gtoal/pitrex>, used to build programs for the PiTrex.

| files | copyright | license |
|---|---|---|
| `src/vectrexInterface.c`, `include/pitrex/via6522.h`, `vectorFont.i`, `rasterFont.i` | Malban and the PiTrex project | no license published |
| `src/pitrexio-gpio.c` | Kevin Koster, 2020; "short" I/O routines by Chris Salomon | no license published |
| `src/bcm2835.c`, `include/pitrex/bcm2835.h` | © 2011–2013 Mike McCauley | **GNU GPL v2** (or a commercial license from the author) |
| `rpi-*.c/h`, `cstubs.c` | © 2013–2018 Brian Sidebotham | MIT (`rpi-base.h`: BSD-style) |
| `include/lib2835/*.h` | © 2016–2019 Arjan van Vught | MIT-style |
| `include/lib2835/ff.h`, `diskio.h`, `lib/libff12c.a` | © 2014–2017 ChaN (FatFs) | FatFs license (BSD-style, 1 clause) |
| `include/vectrex/ini.h` | © 2009–2020 Ben Hoyt (inih) | BSD-3-Clause |
| `lib/*.a`, `obj/standalone/*.o` | compiled from the files above | the licenses of their sources, **bcm2835's GPL v2 included** |

`buildtools/vpy_codegen/src/pitrex/libvpy.rs` contains the glyph table from
PiTrex's `vectorFont.i`.

## Tools and firmware shipped as separate programs

| component | where | license |
|---|---|---|
| **lwtools** 4.24 (`lwasm`, `lwlink`, `lwar`, `lwobjdump`, `lwcc-cpp`), Windows build by Tormod Volden | `ide/frontend/public/tools/` | **GNU GPL v3**. Source: <http://www.lwtools.ca/>. |
| **FFmpeg** via `ffmpeg-static` (npm) | bundled by electron-builder (`asarUnpack`) | **GNU GPL v3 or later**. Run as a separate process. |
| Raspberry Pi boot firmware (`bootcode.bin`, `start.elf`, `fixup.dat`) | `ide/electron/resources/pitrex-sd/` | Broadcom / Raspberry Pi proprietary, redistributable under [its own license](https://github.com/raspberrypi/firmware/blob/master/boot/LICENCE.broadcom) |
| UVMC2 monitor and SD bridge (`MONITOR.BIN`, `sdbridge.elf`) | `ide/electron/resources/uvmc2/` | ours, built from the [UVMC2 SDK](https://github.com/tullulah/uvmc2-sdk) (MIT; links the pico-sdk, BSD-3-Clause) |

## Libraries (fetched by cargo / npm, not included)

* **Rust crates**: anyhow, bincode, clap, glob, serde, serde_json, tempfile,
  thiserror, tokio, toml, tower-lsp and their dependencies are MIT, Apache-2.0
  or both. **colored** is MPL-2.0.
* **npm**: Electron, React, Monaco Editor, xterm.js, flexlayout-react (ISC),
  i18next, zustand, dxf-parser, chokidar, simple-git, better-sqlite3,
  node-pty, vite and others are under permissive licenses. The **Inter** font
  (`@fontsource-variable/inter`) is under the SIL Open Font License 1.1.
  `ffmpeg-static` is GPL (above). `npm ls` lists the full tree.

## Vectrex ROMs, BIOS and documentation

None of this is covered by the MIT grant. It is included for the emulator and
for reference, and its rights stay with their owners.

| material | where | rights |
|---|---|---|
| Vectrex system ROM (BIOS), including Mine Storm | `ide/frontend/src/assets/bios.bin`, `ide/frontend/public/{bios.bin,fastboot.bin}`, `ide/frontend/public/roms/{rom,fastrom}.dat`, `jsvecx_deploy/{romdata,fastromdata}.js` | © 1982 GCE / Milton Bradley and successors |
| Commercial cartridge ROMs and overlay scans | `ide/frontend/public/roms/`, `ide/frontend/public/overlays/` | © GCE / Milton Bradley and successors |
| Homebrew ROMs | `ide/frontend/public/roms/` | their authors (Chris Salomon, and others) |
| `VECTREX.I` (BIOS equates) | `ide/electron/resources/`, `ide/frontend/public/include/` | from Bruce Tomlin's BIOS disassembly lineage |
| *How to program the Vectrex*, BIOS listing and the `DIS/` disassemblies | `docs/vec_prog_docs/` | Christopher Salomon, Bruce Tomlin and the authors named in each folder |

## Example assets

The example projects under `examples/` are ours as code. Some examples
reference other people's games (Donkey Kong, Jetpac, Pang, Snow Bros., Ghosts 'n
Goblins, Zaxxon, Super Mario Bros.), and some use material that is not ours:
music rips (`examples/SnowBros/assets/music/`, `examples/gng/assets/music/`,
`examples/mario_poc/*.mid`), stock images (`examples/mario_poc/`,
`examples/pang*/assets/`), and *Bad Apple!!* (`examples/vrec_player/`,
`examples/vrec_6809_demo/`). Their names, characters, music and images belong to
their owners and are **not** covered by the MIT grant.

## Trademarks

Vectrex and the game titles named above are trademarks of their respective
owners. This project is not affiliated with or endorsed by any of them.
