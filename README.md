# HaulMP Control

**Unofficial** Linux launcher for [HaulMP](https://haulmp.com), the Euro Truck Simulator 2 multiplayer.
It is one small file with nothing else to install: no Python, no Wine setup by hand, no terminal.

Made by [Tay März](https://taymaerz.de).
**Not affiliated with HaulMP, haulmp.online or SCS Software.**

![Welcome screen](docs/screenshots/welcome.png)

## Download

1. Download `HaulMP-Control-…-x86_64.AppImage` from the [latest release](../../releases/latest).
2. Make it executable: right-click › Properties › "Allow executing as program", or `chmod +x HaulMP-Control-*.AppImage`.
3. Start it. First-time setup does everything with one click.

You need Steam with Euro Truck Simulator 2 installed, and Proton (Steam installs "Proton Experimental" for you if ETS2 has run once).
ETS2 must be on an **SSD**: see below.

## What it does

### Step-by-step setup

A short guide walks you through everything:

1. **Before we start** checks Steam, ETS2, your ETS2 profile and your drive, and shows a fix for anything missing.
2. **Setup** runs by itself:
   - it finds Steam, ETS2 and Proton;
   - it checks your PC;
   - it downloads the official `HaulMP-Setup.exe` and checks who signed it;
   - it prepares ETS2's Proton prefix: Microsoft Edge WebView2, drive `E:`, the DirectStorage fix and the console settings HaulMP needs.
3. **Ready** shows what happens when you press Launch, and can add the app to your menu.

| Before we start | Ready to drive |
|---|---|
| ![Checklist](docs/screenshots/checklist.png) | ![Ready](docs/screenshots/ready.png) |

### Play

- **Launch** starts Steam first if it is closed, then HaulMP, which opens ETS2. A tracker shows each stage: Steam, then HaulMP, then ETS2.
- **Stop** shuts everything down, including the Wine prefix.
- **Repair** runs the prefix setup again.
- **Logs:** HaulMP's and ETS2's logs follow live, including every log file the running game opens.
- **Disk reads** show for each process, so you can see when HaulMP hangs.

![Play](docs/screenshots/play.png)

### System check with FPS estimate

The check measures your CPU, memory, GPU and Vulkan driver, and runs a real speed test of the drives your game uses.
It also checks your CPU power mode and GameMode.

You then see:

- the FPS to expect on open roads and in packed multiplayer hotspots such as Prague–Frankfurt;
- the same estimate for each preset, with a recommendation;
- what limits your PC: the CPU or the graphics card;
- the settings that help most, and where to find them.

![System check](docs/screenshots/system.png)

### Live and Community

- **Live:**
  - drivers online out of all slots, per server;
  - how many are driving or parked, their average speed and the buses on the road;
  - road events (accidents, roadworks, police checks) and popular truck brands.

  The data comes only from HaulMP's own APIs: `haulmp.com/api/status`, `map.haulmp.com/api/servers` and `map.haulmp.com/api/live`.
- **Community:** links to HaulMP and the haulmp.online tools: route planner, convoy calculator, guide and more.

| Live | Community |
|---|---|
| ![Live](docs/screenshots/live.png) | ![Community](docs/screenshots/community.png) |

It follows your desktop's light or dark theme and accent colour, and uses your system font.

## "HaulMP timed out checking its skin and event packs"

HaulMP keeps several GB of packs in `%LOCALAPPDATA%\HaulMP`. On Linux that folder is inside ETS2's Proton prefix (`steamapps/compatdata/227300`), on the same drive as the game.
On a hard drive HaulMP's check is too slow and times out. The antivirus advice in the message is for Windows.

**Fix:** move ETS2 to an SSD. In Steam: right-click ETS2 › Properties › Installed Files › Move install folder.
HaulMP Control warns you on the Play tab when anything is on a hard drive.

## Low FPS in busy areas

Busy multiplayer spots (cities, Prague–Frankfurt) are limited by one CPU core, not the GPU. These settings help most:

- mirror quality and mirror draw distance;
- view distance;
- pedestrians;
- shadows.

Also run the game with [GameMode](https://github.com/FeralInteractive/gamemode) and check that your CPU governor is not `powersave`.

## Build from source

```bash
cargo build --release              # target/release/haulmp-control
packaging/build-appimage.sh        # target/HaulMP-Control-<version>-x86_64.AppImage
```

To regenerate the screenshots, use the start flags. For example:

```bash
haulmp-control --tab system --check --screenshot system.png
```

- `--screenshot FILE` saves the window as PNG and quits once data has loaded.
- `--tab` picks the tab.
- `--check` runs the system check.
- `--setup-page N` opens setup page 0 to 3.

GitHub Actions builds the AppImage on every push.
Pushing a tag such as `v0.2.0` also publishes a release with the AppImage attached. The tag must match the version in `Cargo.toml`.
Releases include a `.zsync` file, so AppImageUpdate and Gear Lever can update the app.

Font fallback: [Inter](https://rsms.me/inter/) (SIL Open Font License, see `assets/Inter-LICENSE.txt`).

## License

MIT, see [LICENSE](LICENSE). The bundled Inter font is under the SIL Open Font License (`assets/Inter-LICENSE.txt`).
