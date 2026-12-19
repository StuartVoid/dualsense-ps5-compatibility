# DualSense PS5

A mod for GTA VI on PC that makes a DualSense feel the way the game's PS5 version drives it. Made for the
Xbox Series build **1.0.2.1** of the game. It runs on the layers that play that build (VODKA, larp, VIctory,
darner).

## Do I need VODKA?

**No.** The mod finds the game in memory by itself and opens the DualSense by itself. It works with any PC layer
that runs the Xbox build 1.0.2.1 and loads `.dll` files from a `mods` folder before the game starts (VODKA,
larp/LarpCity, VIctory, darner).

Status: first release. All its tests pass, but it has not yet been tried in game on every layer. Look in
`dualsense-ps5.log` if something does not work.

## Requirements

- GTA VI, Xbox Series build 1.0.2.1 (PC), on a layer as above.
- A DualSense (or DualSense Edge), over USB or Bluetooth, on Windows 10 or 11.
- Nothing else: the C runtime is inside the DLL, so no Visual C++ Redistributable is needed.

## Features

- **Haptics.** The game's haptic sounds, which the PS5 version plays on the pad's actuators, play on your
  DualSense. This works over USB (through the pad's audio) and over Bluetooth.
- **PS5 feel.** The PS5's haptic strength, its band limit for the actuators and its engine haptics. Its rumble
  levels for shakes and impacts. The player 1 light.
- **Speaker.** Phone, calls and the police radio come from the pad's speaker, as on the PS5. Over Bluetooth the
  sound is sent as Opus. `speaker_volume` in the ini turns it down.
- **Light bar and player lights.** The game's own PS5 light colours (police lights and the like) show first.
  The rest of the time the bar shows the game's state: health (or stamina), wanted level in police blue and red,
  stealth (yellow as someone grows suspicious, red when you are spotted) and fuel while you drive. The player lights
  under the touchpad show how full your magazine is, and your wanted stars over it. The game's state is read
  through [ViceHook](https://github.com/0x000NULL/vicehook); without it, only the game's own colours show.
- **Adaptive Speed Limiter** (off by default). The PS5's driving aid: with the gas held lightly, the car keeps
  to the road's speed limit.

## Install

1. Put `dualsense-ps5.dll` and `dualsense-ps5.ini` in the game's `mods` folder (the one your layer loads mods from).
2. Nothing to turn off. With `haptics=1` the mod switches off VODKA's and larp's own DualSense haptics as it loads
   (`LARP_DS_HAPTICS=0`), so they play once. On another layer that has its own, turn those off.
3. Start the game. `mods\dualsense-ps5.log` lists each part and whether it was placed.

Settings are in `dualsense-ps5.ini`. Delete the DLL to uninstall.

## Known limits

- The game's own vibration setting is not read. Turn `haptics` off in the ini instead.
- The light bar stays your layer's.
- A DualSense either rumbles or plays haptics, not both: rumble mode mutes the haptics and the speaker. While
  haptics stream, the mod takes the motors out of the layer's own reports as they go to the pad and plays them in
  the haptics instead, as a low hum on the left actuator (heavy motor) and a higher one on the right (light motor),
  as the PS5 mixes rumble into its haptics. Trigger effects and the light bar go through unchanged. The mod sees
  the reports through the `WriteFile` the layer's executable imports; a layer that writes to the pad some other
  way can still put it in rumble mode.
- Every hook checks the game code it replaces first. On another build, or where another mod already changed that
  code, that part is skipped and the log says so.

## For layer authors

The DLL exports these `extern "C" fn() -> u8` a layer can ask, through `GetModuleHandleW("dualsense-ps5.dll")` and
`GetProcAddress`:

- `dualsense_ps5_streaming`: haptics are streaming to a pad, over USB or Bluetooth. Nothing to do: the mod
  already plays your motors in the haptics.
- `dualsense_ps5_playing`: always 0 since 1.0.3 (it used to ask you to still your motors while haptics sounded).
  `dualsense_ps5_bt_streaming` and `dualsense_ps5_bt_playing` are 1.0.0's names for these two.
- `dualsense_ps5_feel`: the PS5 feel is on. On the PS5, the light bar is dark until the game sets a colour.
- `dualsense_ps5_lights`: 1 since 1.1.0. The mod drives the light bar and the player lights, the game's own PS5
  colours included, and writes them into your DualSense reports as they go out. Leave them alone.

## Build

`cargo build --release` (Rust 1.88+, MSVC). The DLL is `target\release\dualsense_ps5.dll`. Rename it to
`dualsense-ps5.dll`.

## Credits and licence

GPL-3.0-or-later (LICENSE).

- Haptics port: lobomfz, VIctory-xmem#273. Bluetooth haptics, speaker and the standalone mod: StuartVoid.
- PS5 feel, engine haptics, rumble levels, speed limiter and speaker routing: ported from
  [DualSense PS5 Parity 1.3](https://github.com/Chris346logo/dualsense-ps5-parity) (GPL-3.0-or-later).
- Light bar indicator: ported from [DualSense Lightbar Indicator](https://git.gtahub.st/rdtg/dualsense-lightbar-indicator)
  0.1.0 by RDTG (GPL-3.0). The game's own light effects: lobomfz, VIctory-xmem#273.
- Police radio on the speaker: larpcity/larp pull request 3116 (a-elkaim, GPL-3.0).
- Bluetooth speaker report: [DS5Dongle](https://github.com/awalol/DS5Dongle) (MIT).
- Bluetooth haptics report layout: Sdore's research in [SAxense](https://apps.sdore.me/SAxense). No code was copied.
- libopus 1.5.2 (Xiph.Org, BSD-3-Clause, `third-party/opus-1.5.2/COPYING`).
