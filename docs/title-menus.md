# Title menus, developer flags and command-line arguments (game_scarlett_master.exe 1.0.2.1)

Question: does the title have menus that can be unlocked: a graphics settings page that the
console build hides, or developer/debug menus (RAG widget banks, cheat or dev menus, a graphics
debug page), and can settings be changed while the game runs? Offsets are image offsets (base
0x140000000); Ghidra bookmarks for the main places are in category `menus`. Static analysis only
(the game was not run for this). Companion to `docs/title-patch-candidates.md` (second pass, C:
the settings object and its hidden enums).

## Short answer

- **No developer menus are left in the build.** RAGE's widget/bank system (`bkBank`, `bkWidget`,
  RAG), debug-menu text and console commands are compiled out: none of their strings exist, and
  the argument parser has only six named parameters left (below). Nothing to unlock.
- **The Graphics settings page was not shipped on console** (section 5, from the game data).
  The code knows a "Graphics" category, but the text of its title is in none of the title's
  text databases (every language), nor are the texts of PC graphics options; the settings
  screen takes its categories and items from code. Showing the category would give an untitled
  page with unlabeled items at best. What the console does ship for graphics: a graphics-mode
  slider (a quality, a performance and a 4K quality choice), sharpness, motion blur strength,
  HDR and brightness. The console's `settings.xml` holds PC-only fields (`adapterIndex`,
  `outputIndex`, `tripleBuffered`, `vSync`), so the settings code is shared with PC; the menu
  data is not.
- **The archives are readable**: the RPF9 table of contents is not plain, but every entry is
  plain zlib. `victory rpf-scan` (section 5) inflates them and names text labels by hash.
- **Settings can change while the game runs**, through the title's own "request settings" path
  (applied on the next update, render targets that depend on them rebuilt by listeners). This
  is the route an in-game switch would take; nothing was built on it (see "Not done").
- One named parameter is graphics-related: **`-profileSettingsPreset=<name>`** loads a named
  system-settings preset at startup. The layer already passes title arguments (after `--`), so
  it needs no patch, but the preset names are in data and not known yet.

## 1. Command-line arguments the title reads

The layer gives the title its arguments after `--` (`victory run <exe> --execute -- <args>`;
`victory-hle` `kernel.rs` `TitleArgv`, `__p___argc` / `__p___argv`). `scripts/play.ps1` passes
none today. `GetCommandLineA` is not ours: it returns the host's whole command line, which
contains the title's arguments too.

How the title reads them:

| Where | What |
|---|---|
| +0x5a91bd0 | C runtime start: `__p___argv` / `__p___argc` -> `+0x1d109b0` (argc/argv unused there) |
| +0x2216220 | stores argc/argv (`+0x71b6358` / `+0x71b6360`); `argv[1]` starting with `-skipToIIS` sets `+0x74fc238` |
| +0x540ea60 | sysParam lookup: for `-name` returns the next argument (or `""`), for `-name=value` the value; scans argv from the end |
| +0x1cf44b0 | PARAM registration into the list at `+0x71b6350` (name, value at +0x10, next at +0x18) |
| +0x22107b0 | raw search of `GetCommandLineA()` for a substring followed by NUL, space or `=` |

**Named parameters (all six that are registered):**

| Parameter | Registered at | Read at | Use |
|---|---|---|---|
| `-profileSettingsPreset=<name>` | +0x222dd0b (object `+0x7453d90`) | +0x2246194 in `+0x2245220` | loads preset `<name>` (joaat) from the settings manager's preset map (+0x2470/+0x2478) into the settings it then requests (section 3) |
| `-backBufferCount` | +0x5e130f2 (`+0x9ab39b0`) | not traced | swap chain buffers (our layer owns the swap chain) |
| `-disableHangInSafeZone` | +0x220fd7a (`+0x71b62e0`) | +0x2215a60 | by its name, a hang detector |
| `-dontRestartOnSignout` | +0x5a599b6 (`+0x7127428`) | +0x21b7020 | by its name, Xbox sign-out handling |
| `-updateTimersInOldLocation` | +0x5c0b5d9 (`+0x7446248`) | +0x2226130 | by its name, timer update order |
| `-packedTexCoordScaleFactor` | +0x43c5465 (`+0x9c4e1e8`) | not traced | mesh data |

**Raw command-line flags** (substring of the whole command line, `+0x22107b0`):
`+disableSharedPools` and `+enableSharedPools` (+0x2241137 / +0x2241150 in `+0x2240da0`: shared
memory pools are on for Series S (`IsSeriesS` +0x75140) or with `+enableSharedPools`, off with
`+disableSharedPools`), `+randomDebugMemoryFilling` (+0x220ff25, heap debug fill).

**`-skipToIIS`** (only as the first argument) sets `+0x74fc238`, read twice in `+0x2348ed0`, which
then calls `+0x198bb60(handle, 100.0f)`. A developer start shortcut by the look of it; not
tried, not menu related.

**`-forcepack` / `.forcepack`** (+0x45c9e5c in `+0x45c9d90`): a content change set is applied even
when its conditions fail if the string passed with it (its name or path) contains this. Only
shipped packs exist under `pack\`.

None of these opens a menu or exposes graphics settings. Risk of passing them: low for
`-profileSettingsPreset` with an unknown name (the lookup misses and nothing is loaded); the
others change memory/timing behaviour of a console build and are not useful here.

## 2. Content and UI conditions

Data files can carry conditions (`+0x17fcb70`: a list of `(tag hash, bool)` and an expression
string evaluated by `+0x27490f0` with `+0x2748f20` for each term):

- `%name` / `%name=value`: a command-line parameter (registered PARAMs first, then argv via
  `+0x540ea60`). So data could be gated on an argument, but only content change sets
  (`+0x2756f00`, DLC/pack loading) and `+0x1e19350` use this evaluator; the UI uses its own
  condition store.
- `$name=value`: a condition registered in code (`+0x5baf750`, table `+0x77e6f20/+0x77e6f28`).
  Names recovered by joaat: `$build` (`+0x274b910`), `$mp` (`+0x274b990`, constant false: single
  player), `$hd` (`+0x274b970`, the output size against 1920x1080), `$level` (`+0x274b940`), `$script`
  (`+0x274b9e0`); one compares with the constant `"final"` (`+0x274b8e0`, name not recovered),
  one is always false (`+0x4810`, hash 0xc5dc5ebc), one constant false like `$mp` (0xcc62cf9d),
  one calls `+0x5844fd0` (0x2f64eb8b).

The UI's conditions are objects loaded from `platform:/data/ui/loose/uiConditionStore.zmt`
(`+0x5844340`; `+0x5844450` registers each by hash when its vtable +0x28 says so). Their
classes are parser-polymorphic and their names hashed; no platform-name constant (`pc`, `xbsx`,
`scarlett`, `ps5`, ... joaat) appears as an immediate anywhere in the executable, so there is no
single "is PC" compare to flip. (The settings menu's categories turned out not to be gated by
these conditions but chosen in code, and the Graphics page's texts are missing: section 5.)

## 3. Changing settings while the game runs

The settings manager (reached as the object whose interface `*(*[+0xaad3ce0]+8)` returns the
live settings through vfunc +0x48; vtable `+0x6194cc0`, not `+0x6194c50` as first written: the getter +0x5073a10 is at +0x6194d08) keeps several copies of the settings
wrapper (0x6f8 bytes each, the `rage__fwSystemSettingsCollection` at +0x450 in each):

| mgr+ | |
|---|---|
| 0x848 | current (collection at +0xc98: what `GetCurrentSettings` returns) |
| 0xf40 | requested, applied on the next update |
| 0x1638 | requested, deferred apply |
| 0x1d30 | another copy, written after the startup request (`+0x2245220`) and by `+0x5b56420` |
| 0x2450 | listeners told (old, new) on every apply |
| 0x2470/0x2478 | preset map: joaat(name) -> preset (read by `+0x1d704f0`; who fills it not traced) |
| 0x2488 / 0x2489 / 0x248b | flags: apply 0xf40 / `+0x22437a0` (probably saves settings.xml) / deferred apply pending |

- **Request** (`+0x2244bf0`, thunk `+0x22427f0`, vtable slot +0x40): if the new settings differ
  from the current ones (`+0x5925ae0`), `+0x22429a0` (slot +0xa0, `+0x22448c0`) decides whether
  the change needs a deferred apply. If not: copy to +0xf40, set +0x2488. If so: copy to +0x1638,
  set +0x248b and call `[+0x75de450]` vfunc +0x98.
- **Per-update** (`+0xcab420`, slot +0x18, called through `+0xcab240` by the system update `+0xcab0f0` and a task `+0x22b1ee0` registers; whether it runs every frame in play is not known: the overlay counts its calls): +0x2488 -> `+0x2246720` applies +0xf40 through
  `SetSystemSettingsAndApply` (+0x1d70c40) unless a deferred apply is pending; +0x2489 ->
  `+0x22437a0`.
- **Deferred** (`+0x22429d0`, slot +0xa8): +0x248b -> apply +0x1638, clear flags.
- `SetSystemSettingsAndApply` copies the settings, tells the listeners at +0x2450 (old, new), and
  calls the apply function `+0x22434a0`. Listeners rebuild what depends on the settings (~50,
  registered by `+0x21b7a40`: render size, sun shadow map, GI...; `docs/title-patch-candidates.md`,
  second pass, D).

So a live switch is: copy the current wrapper, change members, call the request function with
it (or write +0xf40 and set +0x2488 from the game's own thread). The game's own menu most
likely goes this way for HDR and gamma (graphics members of the same object; the menu side was
not traced). Writing the live
collection (+0xc98) directly, as a memory poke, would not rebuild render targets and the next
apply would overwrite it.

## 4. Other things looked at

- **Cheats**: `+0x3011b60` shows the `CHEAT<n>` / `CHEAT<n>_<m>` feed text when a cheat is
  activated, so a cheat system exists; no graphics effect. Third pass: it is a code-side table
  the release build cannot reach. The d-pad/button task `+0x1bae8b0` feeds `+0x3013500`, which
  hashes the last typed characters and compares them with 0 (the code list is empty); a match
  would show a text, set the save's "cheat used" byte `+0x7f028b3` (saved with the clock and
  weather block, `+0x2880cb0`/`+0x2880d50`) and queue the dispatcher `+0x30135f0` on the
  game's task queue 4 (`+0x2e5b80(4, closure)`), which jumps through the table at `+0x63b6d10`:
  2 heal + repair (`+0x30119e0`), 3 wanted +1 (`+0x2367300`), 4 wanted -1 (`+0x2367cb0`), 6 next
  weather (`+0x23720a0`), 7-15 vehicles by model hash (`+0x3011d30`); 16-18 toggle bytes nothing
  reads. The `CHEAT<n>` texts are in no text database (data, common, script archives). The
  overlay's Cheats tab (`VICTORY_CHEATS`, `victory_hle::title_cheats`) calls the functions inside
  these cheats the same way (queue 4, from a title thread that has the game's queues); its
  module comment lists each function, and the Ghidra bookmarks are in category `cheats`.
  Time of day: `+0x30139e0(h, m, s)` moves the clock on (a day later when the time has passed)
  and sets it through `+0x1ab9b20` (also what loading a save calls); the clock is at
  `+0xab5cdc0` (date) and `+0xab5cdd0` (hours, minutes, seconds).

  **Cheat vehicles.** Cheats 7-15 are small wrappers (`+0x3011ce0`, `+0x3013300`, ... `+0x3013470`)
  that call the spawner `+0x3011d30` with a 64-bit model hash and then the feed text
  `+0x3011b60(n)`; 12 passes the same hash as 7, so there are eight models. 7 and 10 are
  guarded: nothing while the byte `+0x98f78a9` is set or the player's vehicle's kind (+0xfa) is
  12-14. The spawner looks the model up (`+0x0bf810`: the model registry's hash map at
  `+0x76d5cd0`, the model index in the low 22 bits, the model's info through `+0x4e929d0`), calls
  the cheats' per-frame notice `+0x30119a0` (an interface of `[+0xa922f98]`, vtable +0x30 then
  +0x180; what it records was not traced), asks for the model to be loaded at once
  (`+0x3b25440`), and only when the pool `[+0xabbe8c8]` has more than 4 free slots (+0xc minus
  +0x10) and the model is loaded has the vehicle made (`+0x7920b0`) 10 m in front of the
  player (the ped's forward vector, +0x50) and 2 m up. The Cheats tab calls the spawner with
  the wrappers' hashes (keeping 7's and 10's guard), not the wrappers. Names: none in the
  code; only cheat 15's hash shows up in data.rpf (lists of model hashes in PSO data), and the
  function that makes the hashes from names is not found (CityHash64 at `+0x4db9200` is the
  hash maps' hasher, the FNV-1a uses hash 8-byte keys). The tab logs printable strings found
  in the model's info on each spawn, in case a name is there. **Other vehicles**: the spawner
  takes any registered model hash, and the registry's hash map can be walked at run time
  (bucket count `+0x76d5cd4`, 0x58-byte buckets from `+0x76d5cd8`: count +4, keys +8, model
  indices +0x18), but it holds every model (props, peds, buildings too) and the model info's
  type field that would pick the vehicles out was not traced, so no other hashes are offered.

  **Cash** is an inventory item, 0x7c407083 (prices are paid in it, `+0x2ee6090`; the
  transaction summary `+0x18d6930` files it under `joaat("CASH")`), held in inventory areas:
  `+0x2ee6510(inventory id, area)` counts it, and the game's own payments read areas 0x96f2de61
  then 0x545aa73a (`+0x3d5e030`). Inventory changes are transactions: a request (a vtable, a
  reason at +0x10, data from +0x18) handed to the player's inventory (`+0x2ede700`), checked
  and applied by the inventory (`+0xdaac10`). Kinds found: catalog purchase (`+0x655d140`,
  `+0x2ed4930`, catalog `[+0xabb75a0]`), sale (`+0x655d160`, `+0x2ed51e0`, removes the catalog
  entry's items then grants the package of the same id), item moves (`+0x655d1a0`,
  `+0x66246a0`), and **reward packages** (`+0x670ed20`, `+0x1bdfa40`/`+0x1bdfab0`; the
  transaction `+0x1ce8d10` checks the package's requirements and adds its outputs). Packages
  are data (`[+0xabb81f8]`: 0x70-byte entries sorted by id from +0x18, count +0x20, the package
  at +8 with outputs at +0x18 of 0x30 bytes: item, area, amount, condition, modifiers at +0x14;
  inputs +0x28, removals +0x38, requirements +0x48, each with a u16 count 8 bytes on);
  `+0x332fdd0` shows how the game gives one (request: vtable, 0, reason 0x43b7248b, 0, package
  id at +0x18, the rest 0). Add cash picks a package whose only output is cash and that has no
  inputs, removals, requirements, condition or modifiers, the largest up to $100,000, and gives
  it as many times as reach $100,000 (at most 20). Which packages exist is data, so whether one
  qualifies, and whether the HUD shows it at once, is for the first test in the game: the tab
  says so when none does.

  **God mode**: the game's own invincibility flag was not found; the tab refills the health
  with the heal's refill (and its guard) whenever it is below its most, at most every 250 ms,
  on the game's update. **Armour** and **ammo** were not found (the health component's refill
  `+0x186a7b0` resets every 0x44-byte record of the component, which may or may not include
  armour; not traced further).
- **Settings categories**: `+0x3248bb0` maps a settings item's hashes to a category name
  (`+0x324a170`, `+0x324a230`, `+0x324a400`, `+0x324a580`; six item hashes map to "Graphics":
  0x8e5e1907, 0x9a6f7660, 0x66dc3753, 0xea88dc46, 0x274c585e, 0x299f3ebe, plus 0x9a4ecdb1;
  names not recovered). `+0x5a44800` registers the eight menu categories (Audio, Camera, Controls,
  Display, Graphics, Inputs, UI, Gameplay) at +0xcc..+0xe8 of a UI object. Looks like settings
  telemetry/notification bookkeeping, not a menu definition.
- **"Profile Settings"** (+0x28bbbb0) is the save-file display name fallback.
- `common.rpf`, `data.rpf`: RPF9 (`9FPR`); see section 5 for reading them.

## 5. The settings menu in the game data (second pass)

**Reading the archives.** An RPF9 file starts with `9FPR`, then three u32 sizes (+4: the header
region, +8: the table of contents part, +0xc), and a table of contents from +0x40 that is not
plain (`+0x1fb2600` reads it, `+0xfc2540` opens the archive). The entries are plain: each is
one or more zlib streams (header `78 xx`) at 16-byte aligned offsets, the same streams the title
hands DirectStorage with its zlib option (`victory-hle` `dstorage.rs` inflates them). So the
data can be read without the table, by offset:

```
victory rpf-scan F:\GTA\GTA6\data.rpf --out <folder of yours> --labels --find settings_menu
```

writes `index.txt` (every stream: offset, size, first bytes), the streams holding a `--find`
term (text, or `0x`-prefixed u32 such as a label hash), and with `--labels` `labels.tsv`: every
text database's labels as `stream offset, label hash, text` (`victory_game::rpf9`). data.rpf has
28,509 streams; most are RAGE resources (`PRD0` at +0x10), PSO data (`PSIN`) or RBF files
(`RBF0`), whose names are readable. Output stays in the user's folder (docs/asset-policy.md).

**What the settings menu is made of** (RBF files in data.rpf, around stream +0x12061000):
`settings_menu/flow/settings_flow` (the flow: apply, save, restore defaults, HDR and brightness
calibration, safe zone, a memory-budget check before applying, language and control-scheme
warnings), `settings_menu/screens/settings_main` (the screen) and the list item prefabs under
`settings_menu/controls/list_items/`. The screen binds its tabs to
`settings_menu.DataProvider.Categories` and its list to `settings_menu.DataProvider.ItemSource`,
a data provider in the code. Item kinds are mapped to prefabs by name (stepper, slider, toggle,
dropdown, button, info value, HUD element, **graphics preset** (`..._slider_graphics_present`),
language select, radio toggle), with layouts for the default, controls and account
categories. So **which categories and items appear is decided in the code**, not by a
visibility flag in the data; there is nothing in the menu files to flip.

**The Graphics category has no text.** `+0x324a400` maps a settings section's title label hash
to its telemetry category. Named with `labels.tsv` (English text database at data.rpf stream
+0x1b83010): Display, Audio, Account, UI, units, accessibility, the controls/control scheme
sections, mouse and keyboard, look, movement, vibration... all have their text. The one hash it
maps to "GraphicsSetting", 0x9a46cdb1, is in **no text database at all** (every language in
data.rpf, and story000.rpf). The texts of PC graphics options (texture, shadow, reflection...
quality, adapters, windowed modes) are absent too; the one PC leftover is the "video memory
exceeded" warning of the memory-budget check. The struct-type side agrees with the code:
`+0x324a580` puts the settings structures `graphics` (type 0x299f3ebe), `advancedGraphics`
(0x66dc3753) and `video` (0xea88dc46) under "Graphics" (a PSO in data.rpf at stream +0x1c29e000
holds the schemas of the settings structures with these type hashes).

**What the console menu does have for graphics**: the graphics-preset slider item kind, with
three choices in the settings text (a quality mode, a performance mode and a 4K quality mode),
sharpness, motion blur strength, HDR and brightness. The settings' `graphicsQualityPreset`
(graphics, float, 0 in the user's `settings.xml`) is likely what the slider sets (not traced).
If the user's menu shows it, it is the title's own in-game way to trade quality for frame
rate; whether Series X shows it under the layer, and what the performance choice changes, is
for one look in the menu (and the settings probe's log line after changing it).

## Not done, and why

- No load-time patch (a "title menus" switch was considered): nothing in the executable cleanly enables a
  menu (no menu flag byte, no platform compare, no argument that opens one), and the Graphics
  page's texts are not in the data, so letting the category through would show an untitled,
  unlabeled page.
- No settings-menu probe (a "menu probe" switch was considered): the data provider that builds the
  categories was not located. Its binding names (`settings_menu`, `Categories`, item kinds) are
  not joaat hashes anywhere in the executable, so it cannot be found by them; and since the
  data settles the question, a probe would only confirm it.
- No hotkey to switch settings live: the user asked not to lower settings for frame rate now.
  The overlay's menu (F1, "Game settings") now changes them when the user picks levels there
  (`VICTORY_TITLE_SETTINGS_EDIT`, on unless `0`), through section 3's mechanism: the update
  `+0xcab420` calls ours first (`victory_loader::settings_hook`; its first 5 bytes, `push rsi ;
  sub rsp, 20h`, become a jump), which copies manager+0x848 (0x6f8 bytes), sets the levels in
  the copy's collection (+0x450) and calls `+0x2244bf0(manager, copy)` on that thread, right
  before the update looks at +0x2488. The copy function (`+0x1d70750`) copies field by field and
  the one string (+0x668, `+0x47eb00`) by value, so a byte copy of the current wrapper is a valid
  argument and can be freed after. The update's, the thunk's and the request's bytes are
  compared at load, the manager's vtable slot +0x40 before each call. If the update has not run
  for a second while a change waits 1.5 s, the change is made on the thread the update last ran
  on, at the title's next frame wait or input reading, and applied there as the update would
  (`+0x2246720`, then +0x2488 cleared; `VICTORY_TITLE_SETTINGS_FALLBACK`, on unless `0`). The
  levels are read back 1.5 s later and the menu says whether they held.
- If in-game graphics control is wanted later, the realistic routes are the console's own
  graphics-mode slider (section 5) and, beyond it, a layer-side switch built on the request
  function (section 3) with the levels `VICTORY_TITLE_QUALITY` already knows.
