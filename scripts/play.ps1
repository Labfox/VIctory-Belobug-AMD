# Starts the title with the settings this fork is played with (README.md, "How to run it").
#   scripts\play.ps1 -Exe <path of your own copy's executable>
# The frame rate is capped at 30 (VICTORY_FRAME_INTERVAL_MS=33.333; 0 uncaps); intro movies play (-SkipIntro / VICTORY_SKIP_BINK=intro skips the starting intro only).
# -Fast, -Stream and -SoftPages (below) are on by default; -NoFast, -NoStream and -NoSoftPages leave one
# out (-NoSoftPages: the streaming path of 2026-11-27 11:55), and -Safe leaves out all three unless named.
# -Safe         without the newer, faster ways (the first thing to try when something is wrong)
# -RayTracing   the title's own ray-traced indirect light: lit interiors, about a third slower
# -Fsr3         AMD's PC FidelityFX upscaler, FSR 3.1, in place of the title's console one (quality 2560x1440,
#               balanced 2258x1270 or performance 1920x1080 in, 3840x2160 out, the title's own output size):
#               the newest FSR 3.1.x amd_fidelityfx_upscaler_dx12.dll offers, even on a card with FSR 4. Upscaling
#               only (frame generation: -FrameGen). The DLL's folder: [paths].fidelityfx_dir in victory.toml or
#               VICTORY_FIDELITYFX_DIR. The log names the version ("selected PC upscaler"), the sizes at the first
#               upscaling; the menu's Stats tab (F1) shows it under Upscaler.
# -Fsr4K        the same profiles; -FsrVersion 3 (the default: FSR 3.1) or 4 (FSR 4.1.2 where AMD's SDK offers it
#               for the card, FSR 3.1 otherwise). -Fsr3 <profile> is -Fsr4K <profile> -FsrVersion 3.
# -FrameGen     with -Fsr3/-Fsr4K: AMD's FSR frame generation, a frame made between each two of the title's
#               (VICTORY_FSR_FRAMEGEN=1; README.md, "Frame generation"). Needs amd_fidelityfx_framegeneration_dx12.dll
#               next to the upscaler's DLL, from the same AMD FSR SDK 2.4.0 (Kits\FidelityFX\signedbin); without
#               it the log says which file to copy and the run upscales only. The menu's Game settings tab (F1)
#               turns generation on and off while playing. The title's HUD is kept out of interpolation (a copy of
#               the picture before its UI composite; -More @{VICTORY_FRAMEGEN_HUDLESS='0'} without it, the HUD then
#               smears over moving backgrounds); latency grows by about one frame. The overlay's FPS shows presented
#               frames and the title's ("real"). For an even picture cap the title at half the display's refresh:
#               -More @{VICTORY_FRAME_INTERVAL_MS='16.667'} on 120 Hz. Without -FrameGen, what the menu chose last.
# -Borderless   the window over the whole primary screen without a frame, the picture at its own size in the
#               middle, black around it where the screen is wider (3840x2160 on 5120x2160: 640 columns each side);
#               without it the window keeps the picture's 16:9 inside the work area (3754x2112 there), scaled.
# -Build        target\diag (the default, the build all measurements are of) or target\release
#               Light DRED is requested by default for diag and requires --features diagnostics.
# -Fast         the renderer patches and switches measured to save time but still off by default:
#               ports 1, 2, 6 and 7, card copies from 1 MiB, uploads on their own queue, barriers
#               joined, helpers that spin briefly, 12 list threads, a copy at its place in a list
#               no longer holding up a whole submission (VICTORY_PLACED_ORDER: the 17-44 ms stalls
#               while moving), the render-target pool left to the GPU (VICTORY_GPU_ONLY: no guards,
#               copies or landing for it), the title's streaming page-mapping copies done beside its
#               render thread (VICTORY_ASYNC_ALIAS), at most 50 ms a frame waited for new pipelines
#               (a draw whose pipeline is not made yet is left out for a frame or two instead; passes
#               over the screen still wait), DRED kept to the faulting address only, and buffers
#               shaders write through views they pick from the heap brought back to title memory
#               (VICTORY_PICKED_WRITES=2: the two smoothest runs of 2026-11-27, 34 ms busy median),
#               and the title's barrier groups as precise barriers (VICTORY_PRECISE_BARRIERS=1:
#               ~120 full GPU drains a frame instead of ~750; -More @{VICTORY_PRECISE_BARRIERS='0'}),
#               and the title's constant buffers patched onto 256 bytes with a ring twice as big
#               (VICTORY_TITLE_CBV_ALIGN=256, VICTORY_TITLE_RING_PAGES=64: tables with constant
#               buffers keep the title's slots, read in place; it ended the props popping in and
#               out, 2026-11-27), and the title's texture level pump retiring finished batches
#               before it issues more (VICTORY_TITLE_PUMP_RETIRE=1: a job list that touches pages
#               of the last batch no longer waits a second frame for the title to look at it; the
#               log's "title streaming" line every 5 s says how often the first list was held).
#               These are the streaming switches of the build of 2026-11-27 11:55 (c84dac9f), which
#               streamed well; with -SoftPages, -Fast also sets the three played with the software
#               page table (see -SoftPages).
#               Check the log once: "6 of 6 descriptor record stores" patched; if fewer, drop port 2
#               with -More @{VICTORY_PORT_DESCRIPTORS='0'}.
# -Cbv          -Fast and port 5 as well (constant buffers read in place, and the tables that hold
#               them bound at the title's own slots instead of made afresh for every draw; needs
#               port 1, so implies -Fast). It changes every translated shader, so before the first
#               run with it (and after every build that changes the translator), in this order:
#                 scripts\play.ps1 -Cbv -Shaders      (translations with VICTORY_PORT_CBV=1)
#                 scripts\play.ps1 -Cbv -Warm         (their pipelines into the driver's cache)
#                 scripts\play.ps1 -Cbv -Log -Exe ... (the run)
#               Without the first two the run makes every pipeline again and draws little.
#               The log's "renderer port 5" line and the translating threads' line ("with constant
#               buffers kept direct at the title's slots" against "tables made afresh") tell how
#               many tables it keeps direct. -More @{VICTORY_PORT_CBV_TABLES='0'}: made afresh as
#               before (same translations: no new -Shaders/-Warm needed for that).
# -Stream       the title's streaming limits sized for the console raised (not measured yet, so not
#               in -Fast): a batch ring of 32 instead of 16 (VICTORY_TITLE_STREAM_RING=32: the 16 were
#               all in flight while moving, and the next batch waits for the oldest on the render
#               thread) and texture job lists twice as big (VICTORY_TITLE_TEX_JOB_CAPS=2: 2048 pages,
#               1024 changes, 256 new textures a frame; the 64 lists were used up while moving). The
#               log's "title streaming" line says "at most N in flight" and how many lists wait.
#               docs/title-patch-candidates.md has the evidence.
# -SoftPages    streaming through the software page table (VICTORY_SOFT_PAGES=1) and the page copier's
#               rework it builds on, instead of the streaming path of 2026-11-27 11:55 that runs by default
#               (docs/streaming-paths.md: the 11:55 build loaded textures fast and never froze; every
#               build from 16:22 on streamed badly with the table off). With -Fast (or -Cbv) it also
#               sets the switches played with the table: less of our own card time between the
#               title's work (docs/card-time.md, "What was changed"): argument clamps in wider batches
#               of one group each (VICTORY_INDIRECT_BATCH_WIDE=1, VICTORY_CLAMP_SCAN=1) and the parts
#               of a submission prepared together sent in one call with a full wait between them
#               (VICTORY_JOIN_SEND=1; the log's "parts of submissions sent in the call" line). The
#               log's first xmem line says which path runs.
#               And the title's own maps and its reads into the table
#               (VICTORY_SOFT_TITLE_MAPS=2, VICTORY_SOFT_WRITE_PAGES=1; docs/xbox-api-notes.md); each is
#               undone with -More, as -Fast's polls of the title's batch ring are
#               (VICTORY_TITLE_PUMP_POLL, VICTORY_TITLE_PUMP_WAIT_US, VICTORY_TITLE_POLL_MID):
#               -More @{VICTORY_SOFT_TITLE_MAPS='0'}
# -Memory       now the default (play-20261128-014526: 94 % of the budget down to 90 %), kept so
#               old command lines work; VICTORY_POOL_BLOCK_MB=64 and VICTORY_POOL_EVACUATE=0 undo it.
#               Sparse blocks whose textures a slot holds are also moved into fuller blocks from 80 %
#               of the budget (VICTORY_POOL_REPACK, on). Before: blocks of 32 MiB instead of 64 (a
#               texture that lives long holds half as much; the model in pool.rs gives 6 % less of the
#               card for the same textures) and, from 80 % of the budget up to the policy's line,
#               blocks under half full emptied of the textures nothing holds and nothing used for 5 s
#               (VICTORY_POOL_EVACUATE=1: they come back at their next use, in fuller blocks; with
#               both, 12 % less in the model, were nothing in those blocks held by a slot). The
#               log's "blocks of textures under half full" line every 5 s says how much of those
#               blocks nothing holds and how much was emptied; "video memory by what made it" says
#               where the rest of the card's memory goes.
# -Log        also write the log to %LOCALAPPDATA%\revictory\logs\play-<time>.log
#               (outside the repository, as logs hold game data)
# -StreamLog    also write the streaming log (every DirectStorage request with its times, and each
#               second what the title's page-mapping calls cost) to the same folder, stream-<time>.log
# -Warm        instead of playing, make ahead the host pipelines earlier runs drew with
#               ("victory warm --used"), with the very settings the same switches play with, so the
#               driver's cache holds what the run will ask for. After every build, and before the
#               first run with -Cbv (run "victory shaders" with VICTORY_PORT_CBV=1 before that).
#               -Exe is not needed with it.
# -WarmAll      as -Warm, for every pipeline the runs ever recorded (VICTORY_PIPELINE_BOOK=1), drawn
#               with or not: what new areas will ask for. Long the first time (an hour or so); it
#               goes on where it was stopped. Run it once more after updating to the warm that keeps
#               to 8 processes: earlier warms started 21, and AMD's driver keeps what only 10
#               processes of one executable compile at a time where the runs read it. What earlier
#               warms made is made again; most of it comes from the driver's cache in a few ms
#               (2,000 in 3 s), the rest is what the runs would have compiled.
#               Do not play while a warm runs: with 10 victory.exe processes or more, the run
#               neither finds nor keeps what the driver compiled before.
# -Shaders      instead of playing, translate every shader into the cache ("victory shaders") with
#               the very settings the same switches play with: needed before -Warm with -Cbv.
#               -Exe is not needed with it.
# -Jobs N       with -Warm/-WarmAll: N pipelines made at once (default: two thirds of the logical
#               cores), on threads of at most 8 processes (VICTORY_WARM_PROCESSES); with -Shaders:
#               N translating threads (default: every core). Run "victory shaders" first after a
#               translator change, so the processes do not each translate the shaders they need.
# -More         other settings: -More @{VICTORY_PANEL='1'}
# -Console      series-x (the default) or series-s: the console model the title sees. It picks its
#               resolution and memory budgets by it.
# -Victory      another victory.exe to run with these same settings (an older build, to compare)
# Run it from a normal window, not as administrator: the driver then keeps its shader cache elsewhere.
param(
    [string]$Exe,
    [string]$Victory,
    [switch]$Safe,
    [switch]$RayTracing,
    [ValidateSet('quality', 'balanced', 'performance')][string]$Fsr4K,
    [ValidateSet('quality', 'balanced', 'performance')][string]$Fsr3,
    [ValidateSet('3', '3.1', '4')][string]$FsrVersion = '3',
    [switch]$FrameGen,
    [switch]$Borderless,
    [switch]$SkipIntro,
    [ValidateSet('series-x', 'series-s')][string]$Console,
    [ValidateSet('diag', 'release')][string]$Build = 'diag',
    [switch]$Fast,
    [switch]$NoFast,
    [switch]$Cbv,
    [switch]$Stream,
    [switch]$NoStream,
    [switch]$SoftPages,
    [switch]$NoSoftPages,
    [switch]$Memory,
    [switch]$GpuOpt,
    [switch]$Log,
    [switch]$StreamLog,
    [switch]$Warm,
    [switch]$WarmAll,
    [switch]$Shaders,
    [int]$Jobs = 0,
    [hashtable]$More = @{}
)
if ($WarmAll) { $Warm = $true }
# -Fast, -Stream and -SoftPages are the defaults (2026-11-28: every run is played with them);
# -NoFast, -NoStream, -NoSoftPages leave one out, -Safe leaves out all three unless named.
if (-not $Safe) {
    if (-not $NoFast) { $Fast = $true }
    if (-not $NoStream) { $Stream = $true }
    if (-not $NoSoftPages) { $SoftPages = $true }
}
if ($NoFast) { $Fast = $false }
if ($NoStream) { $Stream = $false }
if ($NoSoftPages) { $SoftPages = $false }
if (-not $Warm -and -not $Shaders -and -not $Exe) { Write-Host "-Exe <path of your own copy's executable> is needed (or -Warm, -Shaders)."; exit 1 }
$settings = @{
    VICTORY_TEXTURE_NO_WAIT = '1'; VICTORY_RELAY = '2'; VICTORY_WIDE_BACK = '1'; VICTORY_CARD_REHASH_RUNS = '1'
    VICTORY_JOIN_COPIES = '1'; VICTORY_INDIRECT_WINDOW = '1'; VICTORY_RELAY_COPY = '1'; VICTORY_CARD_STEPS = '2'
    VICTORY_INDIRECT_BATCH = '2'; VICTORY_MAP_THREADS = '1'; VICTORY_TITLE_PRIORITIES = '0'; VICTORY_CARD_AWAKE = '1'
    VICTORY_SHOW_AFTER = '1'; VICTORY_AMBIENT = '0.8'
    # A workaround, not a fix: trees and props vanish for a frame in some sessions, and a run without table
    # templates (tables made slot by slot, as before them) showed none of it. Not shown to be the cause: runs
    # with them showed none either. Costs the translating threads time. -More @{VICTORY_TABLE_TEMPLATES='1'}: on.
    VICTORY_TABLE_TEMPLATES = '0'
    # The title's own 30 fps cap, for steady pacing while the frame takes more than 33 ms at times.
    # -More @{VICTORY_FRAME_INTERVAL_MS='0'} uncaps it, '16.667' for 60 (also live in the menu).
    VICTORY_FRAME_INTERVAL_MS = '33.333'
}
# The cap the menu was set to last (F1; -More @{VICTORY_FRAME_INTERVAL_MS=...} wins over it).
$saved = Join-Path $env:LOCALAPPDATA 'revictory\overlay.txt'
if (Test-Path $saved) {
    $cap = Select-String -Path $saved -Pattern '^\s*frame_interval_ms\s*=\s*([0-9.]+)\s*$' | Select-Object -Last 1
    if ($cap) { $settings.VICTORY_FRAME_INTERVAL_MS = $cap.Matches[0].Groups[1].Value }
}
if ($Build -eq 'diag') { $settings.VICTORY_D3D12_DRED = 'light' }
if ($Safe) {
    $settings.VICTORY_UNDER_WIDE = '0'; $settings.VICTORY_LAND_ECHO = '0'
} else {
    $settings.VICTORY_THIN = '1'; $settings.VICTORY_JOIN_PARTS = '8'; $settings.VICTORY_UPLOAD_AHEAD = '1'
}
if ($RayTracing) { $settings.VICTORY_BVH_BUILDER = '1' }
if ($Fsr3) {
    if ($Fsr4K -and $Fsr4K -ne $Fsr3) { Write-Host "-Fsr3 ${Fsr3} and -Fsr4K ${Fsr4K}: give one profile."; exit 1 }
    $Fsr4K = $Fsr3; $FsrVersion = '3'
}
if ($Fsr4K) { $settings.VICTORY_FSR_4K = $Fsr4K.ToLowerInvariant(); $settings.VICTORY_FSR_VERSION = $FsrVersion }
if ($FrameGen) {
    if (-not $Fsr4K) { Write-Host "-FrameGen needs -Fsr3 or -Fsr4K: frame generation takes the PC upscaler's depth and motion vectors."; exit 1 }
    $settings.VICTORY_FSR_FRAMEGEN = '1'
}
if ($Borderless) { $settings.VICTORY_BORDERLESS = '1' }
if ($SkipIntro) { $settings.VICTORY_SKIP_BINK = 'intro' }
if ($Fast -or $Cbv) {
    $settings.VICTORY_PORT_GUARD = '1'; $settings.VICTORY_PORT_JOURNAL = '1'
    $settings.VICTORY_PORT_DESCRIPTORS = '1'; $settings.VICTORY_PORT_CONSTANTS = '1'
    $settings.VICTORY_CARD_BUFFERS_MIN_MB = '1'; $settings.VICTORY_UP_QUEUE = '1'
    $settings.VICTORY_JOIN_BARRIERS = '1'; $settings.VICTORY_WIDE_SPIN = '200'
    $settings.VICTORY_THIN_THREADS = '12'; $settings.VICTORY_PLACED_ORDER = '1'
    $settings.VICTORY_GPU_ONLY = '1'; $settings.VICTORY_ASYNC_ALIAS = '1'
    $settings.VICTORY_PIPELINE_WAIT_MS = '50'; $settings.VICTORY_PIPELINE_BOOK = '1'
    $settings.VICTORY_DSTORAGE_PRIORITY = 'below'; $settings.VICTORY_PICKED_WRITES = '2'
    $settings.VICTORY_PRECISE_BARRIERS = '1'
    $settings.VICTORY_TITLE_CBV_ALIGN = '256'; $settings.VICTORY_TITLE_RING_PAGES = '64'
    $settings.VICTORY_TITLE_PUMP_RETIRE = '1'
    # Its ring polled whether a list is issued or not, its lock tried for 1.5 ms at most, and once more a
    # frame on the main thread (play-20261128-212138 and 212351: no window with the queue stalled).
    $settings.VICTORY_TITLE_PUMP_POLL = '1'; $settings.VICTORY_TITLE_PUMP_WAIT_US = '1500'
    $settings.VICTORY_TITLE_POLL_MID = '1'
    # The end of each submission on a thread of its own (play-20261128-214826 against the A/B turns of
    # 213945 in the same place, standing: 32.1 against 30.8 fps uncapped, the submitting thread 28.0 against 30.0 ms).
    $settings.VICTORY_SEND_STAGE = '1'
    # The title's cache-flush list in the call of the lists around it (play-20261128-041402 against
    # 041610: 29.0 against 27.8 fps median, the submit thread 29-30 against 32-33 ms a frame).
    $settings.VICTORY_TITLE_SUBMIT_MERGE = '1'
    # (With -SoftPages only: they came with the builds whose streaming was reworked, after 11:55.)
    if ($SoftPages) { $settings.VICTORY_INDIRECT_BATCH_WIDE = '1'; $settings.VICTORY_CLAMP_SCAN = '1'; $settings.VICTORY_JOIN_SEND = '1' }
    if ($Build -eq 'diag') { $settings.VICTORY_D3D12_DRED = 'faults' }
}
if ($Cbv) { $settings.VICTORY_PORT_CBV = '1' }
if ($Stream) { $settings.VICTORY_TITLE_STREAM_RING = '32'; $settings.VICTORY_TITLE_TEX_JOB_CAPS = '2' }
# The streaming path: 11:55's unless -SoftPages (docs/streaming-paths.md).
if ($SoftPages) {
    $settings.VICTORY_SOFT_PAGES = '1'
    # The title's scattered maps without a system call in its call, pages mapped when touched, and
    # DirectStorage writing into the pages themselves (play-20261128-212351: the longest call 31 ms
    # against 266 with TITLE_MAPS=1).
    $settings.VICTORY_SOFT_TITLE_MAPS = '2'; $settings.VICTORY_SOFT_WRITE_PAGES = '1'
}
if ($Memory) { $settings.VICTORY_POOL_BLOCK_MB = '32'; $settings.VICTORY_POOL_EVACUATE = '1' }
if ($GpuOpt) {
    $settings.Remove('VICTORY_CARD_BUFFERS_MIN_MB')
    $settings.VICTORY_JOIN_BARRIERS_MORE = '1'; $settings.VICTORY_JOIN_CLAMP_BARRIERS = '1'
    $settings.VICTORY_TARGET_BARRIERS = '1'; $settings.VICTORY_CARD_BUFFERS_MIN_KB = '256'
    $settings.VICTORY_LEGACY_MUL = 'data'; $settings.VICTORY_SUBMIT_PREP = 'full'
}
if ($Log) {
    $name = 'play-' + (Get-Date -Format 'yyyyMMdd-HHmmss') + $(if ($Cbv) { '-cbv' } elseif ($Fast) { '-fast' } else { '' }) + $(if ($SoftPages) { '-softpages' } else { '' }) + '.log'
    $settings.VICTORY_LOG_FILE = Join-Path $env:LOCALAPPDATA "revictory\logs\$name"
    Write-Host "Log: $($settings.VICTORY_LOG_FILE)"
}
if ($StreamLog) {
    $dir = Join-Path $env:LOCALAPPDATA 'revictory\logs'
    New-Item -ItemType Directory -Force $dir | Out-Null
    $settings.VICTORY_DSTORAGE_LOG = Join-Path $dir ('stream-' + (Get-Date -Format 'yyyyMMdd-HHmmss') + '.log')
    Write-Host "Streaming log: $($settings.VICTORY_DSTORAGE_LOG)"
}
foreach ($k in $More.Keys) { $settings[$k] = $More[$k] }

# (PowerShell names are not case-sensitive: $Victory, the parameter, is
# this same variable, so the default is taken only when none was given.)
if (-not $Victory) { $Victory = Join-Path $PSScriptRoot "..\target\$Build\victory.exe" }
$victory = $Victory
Write-Host "victory.exe: $victory"
if (-not (Test-Path $victory)) { Write-Host "No $victory. Build it first (README.md)."; exit 1 }
if (-not $Warm -and -not $Shaders -and -not (Test-Path $Exe)) { Write-Host "No $Exe."; exit 1 }
# (Other settings left over in this window go; where your files are stays.)
$paths = 'VICTORY_CONFIG', 'VICTORY_GAME_DIR', 'VICTORY_CACHE_DIR', 'VICTORY_DATA_DIR', 'VICTORY_FIDELITYFX_DIR'
$inherited = @(Get-ChildItem Env:VICTORY_* | Where-Object { $_.Name -notin $paths })
foreach ($entry in $inherited) { Remove-Item "Env:$($entry.Name)" }
foreach ($k in $settings.Keys) { Set-Item "Env:$k" $settings[$k] }
# The FidelityFX DLLs (FSR 3.1 upscaler, frame generation): bin\fidelityfx-2.4.0
# in this repository when nothing else names their folder (VICTORY_FIDELITYFX_DIR,
# or victory.toml's [paths].fidelityfx_dir, which this leaves alone).
$ffx = Join-Path $PSScriptRoot '..\bin\fidelityfx-2.4.0'
$config = if ($env:VICTORY_CONFIG) { $env:VICTORY_CONFIG } else { Join-Path $PSScriptRoot '..\victory.toml' }
$ffxNamed = (Test-Path $config) -and (Select-String -Path $config -Pattern '^\s*fidelityfx_dir\s*=' -Quiet)
if (-not $env:VICTORY_FIDELITYFX_DIR -and -not $ffxNamed -and (Test-Path $ffx)) {
    $env:VICTORY_FIDELITYFX_DIR = (Resolve-Path $ffx).Path
}
$discarded = $inherited | Where-Object {
    $_.Name -notin $More.Keys -and -not $_.Value.Equals([Environment]::GetEnvironmentVariable($_.Name))
} | Sort-Object Name
if ($discarded) {
    Write-Host "Discarded inherited values for $($discarded.Name -join ', '). Use -More to pass them explicitly."
}
Push-Location (Join-Path $PSScriptRoot '..')   # victory.toml is looked for here
try {
    $jobsArg = @(if ($Jobs -gt 0) { '--jobs', "$Jobs" })
    if ($Shaders) {
        & $victory shaders @jobsArg
    } elseif ($WarmAll) {
        & $victory warm @jobsArg
    } elseif ($Warm) {
        & $victory warm --used @jobsArg
    } else {
        $Exe = (Resolve-Path $Exe).Path
        $consoleArg = @(if ($Console) { '--console', $Console })
        & $victory run $Exe --execute @consoleArg
        # How the process ended, in the log too: an abort or failed allocation (0xC0000409), a stack
        # overflow (0xC00000FD), an access violation (0xC0000005), Ctrl+C or the console closed
        # (0xC000013A), the device lost (0x887A0005), ended from outside, e.g. Task Manager (1).
        $code = $LASTEXITCODE
        if ($null -ne $code) {
            $hex = '0x{0:X8}' -f $code
            $how = switch ($hex) {
                '0x00000000' { 'ended normally' }
                '0xC0000409' { 'a fast fail: an abort (Rust: a failed allocation or a panic while panicking), or the C runtime''s' }
                '0xC00000FD' { 'a stack overflow' }
                '0xC0000005' { 'an access violation' }
                '0xC000013A' { 'Ctrl+C or the console window closed' }
                '0x887A0005' { 'the host GPU device was lost' }
                '0x00000001' { 'ended from outside (Task Manager and the like) or an error' }
                default { 'see the log''s last lines' }
            }
            $line = "victory.exe exited with $hex ($how); it was $victory"
            Write-Host $line
            if ($Log) {
                $stamp = (Get-Date).ToUniversalTime().ToString("yyyy-MM-dd'T'HH:mm:ss.ffffff'Z'")
                Add-Content -Path $settings.VICTORY_LOG_FILE -Value "$stamp  INFO play.ps1: $line" -Encoding utf8
            }
        }
    }
} finally {
    Pop-Location
    # The settings go with the run: left in the window, a later victory.exe started by hand
    # (a warm) took VICTORY_LOG_FILE along and wrote over the run's log.
    foreach ($k in $settings.Keys) { Remove-Item "Env:$k" -ErrorAction SilentlyContinue }
}
