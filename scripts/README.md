# Measurement scripts

## Dashboard scenarios on Windows

These scripts compare the `dashboard` guest in `nak` with a React build of the same page in Chrome and Firefox.
Each script opens one target, drives one scenario and prints one result block.
A block is a list of `name<TAB>value<TAB>unit` lines between `BEGIN <scenario>` and `END <scenario>`.

| Script | Scenario |
| :--- | :--- |
| `measure-cold-start.ps1` | Process start to the first frame, over several starts. |
| `measure-memory-at-rest.ps1` | Private working set after 15 s at rest. |
| `measure-resize.ps1` | `MoveWindow` every 16 ms for 20 s, page area 1280x800 down to 800x500 and back. |
| `measure-wheel-scroll.ps1` | Wheel notches at a fixed rate for 20 s. |
| `measure-hover-sweep.ps1` | The cursor crosses a row of `Open` buttons, one move every 16 ms. |
| `measure-open-clicks.ps1` | 50 clicks on one `Open` button. |
| `measure-click-to-screen.ps1` | 50 clicks on one `Open` button, each timed to the first change of the click counter on the screen. |
| `measure-live-at-rest.ps1` | Live on for 20 s with no input. |
| `measure-dist-size.ps1` | Bytes and `gzip -9` bytes of every file of a React build. |

### Targets

| Target | Arguments |
| :--- | :--- |
| `-Target nak` | `-Nak <nak.exe> -Pack <dashboard.nak> -Engine interpreter\|jit`, optional `-Present fifo\|mailbox\|immediate` |
| `-Target chrome`, `-Target firefox` | `-Dist <folder with index.html> -Mode plain\|content-visibility\|virtual`, optional `-BrowserPath <exe>` |

`-Layout grid|masonry` works with every target. `measure-resize.ps1 -Live` runs the resize with Live on.
`measure-resize.ps1 -Drag` drags the bottom right corner of the window through the same sizes.

### One command per script

```powershell
pwsh -NoProfile -File scripts/measure-cold-start.ps1 -Target nak -Nak <nak.exe> -Pack <dashboard.nak> -Engine jit -Starts 10
```

```powershell
pwsh -NoProfile -File scripts/measure-cold-start.ps1 -Target chrome -Dist <dist> -Mode plain -Cache primed -Starts 10
```

```powershell
pwsh -NoProfile -File scripts/measure-memory-at-rest.ps1 -Target firefox -Dist <dist> -Mode virtual
```

```powershell
pwsh -NoProfile -File scripts/measure-resize.ps1 -Target nak -Nak <nak.exe> -Pack <dashboard.nak> -Engine interpreter -Layout masonry -Live
```

```powershell
pwsh -NoProfile -File scripts/measure-wheel-scroll.ps1 -Target chrome -Dist <dist> -Mode content-visibility -NotchesPerSecond 20
```

```powershell
pwsh -NoProfile -File scripts/measure-hover-sweep.ps1 -Target firefox -Dist <dist> -Sweeps 10
```

```powershell
pwsh -NoProfile -File scripts/measure-open-clicks.ps1 -Target chrome -Dist <dist> -Clicks 50
```

```powershell
pwsh -NoProfile -File scripts/measure-resize.ps1 -Target nak -Nak <nak.exe> -Pack <dashboard.nak> -Engine jit -Live -Drag
```

```powershell
pwsh -NoProfile -File scripts/measure-click-to-screen.ps1 -Target chrome -Dist <dist> -Mode virtual -Clicks 50
```

```powershell
pwsh -NoProfile -File scripts/measure-live-at-rest.ps1 -Target nak -Nak <nak.exe> -Pack <dashboard.nak> -Engine jit -Layout grid
```

```powershell
pwsh -NoProfile -File scripts/measure-dist-size.ps1 -Dist <dist> -Pack <dashboard.nak> -Nak <nak.exe>
```

### What every run sets up

* The page area is 1280x800 device pixels in all three targets.
* The `nak` window is taller than that by the height of its tab bar.
* A browser gets a new profile in a temporary folder, deleted when the run ends.
* `python -m http.server` serves the React build on `127.0.0.1`, on a free port.
* Chrome and Firefox run with a device scale factor of 1, so one CSS pixel is one device pixel.
* Both browsers get a proxy on a closed local port, which keeps every other host out of reach.
* `measure-cold-start.ps1 -Cache primed` keeps one profile for all its starts, so the font comes from the cache.

### Mouse input

* Wheel, cursor and click input is sent only to the window the script opened.
* Before every event the script checks that this window is in the foreground and under the cursor.
* A moved cursor or a lost foreground stops the scenario, and the block then holds `status<TAB>not run` with the reason.
* The cursor returns to the position it had before the run.

### What a block holds

* Every block starts with the target, its version, the mode or engine, the layout, the refresh rate and the scaling.
* A `nak` block holds what is visible from outside the process.
  That is the startup stages of `--measure-startup`, counts, CPU time and memory.
* With Live on, the `nak` block also holds the guest frames, read off the first progress bar on the screen.
* A browser block adds what the page reports through a probe script.
  That is `requestAnimationFrame` intervals, long animation frames, event timing and paint timing.
* CPU time comes from two process snapshots and moves in steps of 15.6 ms.

### Click to the screen

* One click before the measured ones finds the counter, as the pixels that change in the bar above the cards.
* Around each click a thread copies that rectangle of the screen until it changes.
* It copies from 12 ms before the press to at most 80 ms after the release.
* The block times each click from its press and from its release.
* Both times end at the first copy that shows the change.
* The block prints the interval between two copies and the cost of one copy, which bound the resolution.
* `nak` counts a click on the press, the React apps on the release.

### Requirements

PowerShell 7, Python 3 with `psutil`, Chrome and Firefox. No WebDriver binary is needed.
Chrome is driven over its DevTools protocol and Firefox over WebDriver BiDi, both through a local WebSocket.

### Linux

The dashboard scripts cover Windows only for now.

## Hardware counters on Linux

`measure-counters.sh` runs the pinned multi-pass measure tests under `perf stat`.

```bash
bash scripts/measure-counters.sh [filter]
```
