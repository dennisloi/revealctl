# Reveal Analyzer "Detect USB" hang on Fedora — test setup

## The problem
Reveal (`revealrva`) does not open the cable itself: it starts `cableservermain`
and talks to it on `127.0.0.1:4001`. On Fedora that fails twice:

1. **cableserver exits at startup** — `BaseSystem::getInstallPath()` uses `$TOOLRTF`,
   else `QCoreApplication::applicationDirPath()+"/../.."`, which is empty before the
   QApplication exists → looks for `/../../ispfpga` →
   `Error : Diamond Programmer install is not correct.`
   **Workaround:** `TOOLRTF=/opt/lscc/diamond/3.14`.

2. **cableserver deadlocks on Detect** — `libsftcjtag.so` embeds an old libusb-1.0
   and exports its `libusb_*` symbols. Fedora's `libusb-0.1.so.4` is *libusb-compat*,
   which forwards to the system libusb-1.0. That library's call to `libusb_ref_device`
   resolves to Lattice's embedded copy (different struct layout) → it locks a garbage
   mutex → hangs forever.
   **Workaround:** give Diamond a standalone legacy libusb-0.1 (0.1.12) that does not
   use libusb-1.0, via `LD_LIBRARY_PATH`.

Flashing works because the programmer doesn't go through `usb_init()` from libusb-0.1.

## Files
| File | Purpose |
|---|---|
| `repro.c` / `Makefile` | Loads `libsftcjtag.so.1` then `libusb-0.1.so.4` exactly like cableservermain, calls `usb_init/find_busses/find_devices`, lists devices. Watchdog → exit 2 on hang. |
| `run_test.sh` | Runs scenarios with Diamond's `LD_LIBRARY_PATH`: `baseline`, `control`, `fixed` (or all). Dumps the stack on hang. |
| `build_libusb_legacy.sh` | Downloads libusb 0.1.12 from SourceForge, builds the C library into `./lib`. |
| `revealrva-fixed.sh` | Launches Reveal with `TOOLRTF` + `./lib` on `LD_LIBRARY_PATH`, killing a stale cableserver first. |

## Usage
```sh
./run_test.sh                 # baseline=HANG, control=OK, fixed=skipped (no lib yet)
./build_libusb_legacy.sh      # needs network; produces lib/libusb-0.1.so.4
./run_test.sh fixed           # expected: OK, cable 0403:6010 listed
./revealrva-fixed.sh          # then click Detect in the GUI
```
Unbind or unload the `ftdi_sio` kernel driver first.

## Expected results
| Scenario | libsftcjtag loaded | libusb-0.1 used | Expected |
|---|---|---|---|
| baseline | yes | Fedora libusb-compat | HANG (reproduces the bug) |
| control  | no  | Fedora libusb-compat | OK (proves the conflict is the cause) |
| fixed    | yes | `./lib` legacy 0.1.12 | OK (validates the workaround) |

Alternative to building: copy `libusb-0.1.so.4` from a distribution that still ships the original one into
`./lib`, **if** `ldd` there shows no `libusb-1.0` dependency.
