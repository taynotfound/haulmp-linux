# HaulMP Control

**Unofficial** Linux launcher for [HaulMP](https://haulmp.com), the Euro Truck Simulator 2 multiplayer.
It is one small file with nothing else to install: no Python, no Wine setup by hand, no terminal.

Made by [Tay März](https://taymaerz.de).
**Not affiliated with HaulMP, haulmp.online or SCS Software.**

## Download

1. Download `HaulMP-Control-…-x86_64.AppImage` from the [latest release](../../releases/latest).
2. Make it executable: right-click › Properties › "Allow executing as program", or `chmod +x HaulMP-Control-*.AppImage`.
3. Start it. First-time setup does everything with one click.

You need Steam with Euro Truck Simulator 2 installed, and Proton (Steam installs "Proton Experimental" for you if ETS2 has run once).
ETS2 must be on an **SSD**: see below.

## What it does

- **First-time setup**, fully automatic:
  - finds Steam, ETS2 and Proton;
  - checks your PC;
  - downloads the official `HaulMP-Setup.exe` and checks who signed it;
  - prepares ETS2's Proton prefix: Microsoft Edge WebView2, drive `E:`, the DirectStorage fix, and the console settings HaulMP needs;
  - optionally adds itself to your app menu.
- **Play:** Launch starts Steam first if it is closed, then HaulMP, which opens ETS2. Stop shuts everything down, including the Wine prefix. Repair runs the prefix setup again.
- **Watch:** follows HaulMP's and ETS2's logs live, including every log file the running game opens. It shows disk reads per process, so you can see when HaulMP hangs.
- **System check:** CPU, memory, GPU and Vulkan, plus a real speed test of the drives your game uses.
- **Live:** drivers online, a 24-hour chart, servers with in-game time, service status, busiest cities and upcoming convoys. The data comes from the community APIs at [stats.haulmp.online](https://stats.haulmp.online) and [events.haulmp.online](https://events.haulmp.online).
- **Community:** links to HaulMP and the haulmp.online tools: route planner, convoy calculator, guide and more.

It follows your desktop's light or dark theme and accent colour, and uses your system font.

## "HaulMP timed out checking its skin and event packs"

HaulMP keeps several GB of packs in `%LOCALAPPDATA%\HaulMP`. On Linux that folder is inside ETS2's Proton prefix (`steamapps/compatdata/227300`), on the same drive as the game.
On a hard drive HaulMP's check is too slow and times out. The antivirus advice in the message is for Windows.

**Fix:** move ETS2 to an SSD. In Steam: right-click ETS2 › Properties › Installed Files › Move install folder.
HaulMP Control warns you on the Play tab when anything is on a hard drive.

## Low FPS in busy areas

Busy multiplayer spots (cities, Calais–Duisburg) are limited by one CPU core, not the GPU. These settings help most:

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

GitHub Actions builds the AppImage on every push.
Pushing a tag such as `v0.2.0` also publishes a release with the AppImage attached. The tag must match the version in `Cargo.toml`.
Releases include a `.zsync` file, so AppImageUpdate and Gear Lever can update the app.

Font fallback: [Inter](https://rsms.me/inter/) (SIL Open Font License, see `assets/Inter-LICENSE.txt`).
