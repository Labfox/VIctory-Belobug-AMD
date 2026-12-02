@echo off
rem The settings scripts\play.ps1 plays with by default (-Fast -Stream; keep in step with
rem it); victory-play.cmd adds what -SoftPages does unless given the word nosoftpages.
rem Called by victory-play.cmd and victory-shaders.cmd; not meant to be run alone.

rem Where the game is: the folder these files are in.
set "VICTORY_GAME_DIR=%~dp0."

rem The folder holding AMD's amd_fidelityfx_upscaler_dx12.dll (FidelityFX SDK,
rem Kits\FidelityFX\signedbin), for "victory-play.cmd fsr3": a "fidelityfx"
rem folder next to these files if there is one; or name yours here, e.g.
rem   set "VICTORY_FIDELITYFX_DIR=C:\victory-data\fidelityfx-2.4.0"
rem (else [paths].fidelityfx_dir in a victory.toml next to these files).
rem For "victory-play.cmd fsr3 framegen" the same folder also holds
rem amd_fidelityfx_framegeneration_dx12.dll from the same SDK release.
if not defined VICTORY_FIDELITYFX_DIR if exist "%~dp0fidelityfx\amd_fidelityfx_upscaler_dx12.dll" set "VICTORY_FIDELITYFX_DIR=%~dp0fidelityfx"

rem Base settings.
set VICTORY_TEXTURE_NO_WAIT=1
set VICTORY_RELAY=2
set VICTORY_WIDE_BACK=1
set VICTORY_CARD_REHASH_RUNS=1
set VICTORY_JOIN_COPIES=1
set VICTORY_INDIRECT_WINDOW=1
set VICTORY_RELAY_COPY=1
set VICTORY_CARD_STEPS=2
set VICTORY_INDIRECT_BATCH=2
set VICTORY_MAP_THREADS=1
set VICTORY_TITLE_PRIORITIES=0
set VICTORY_CARD_AWAKE=1
set VICTORY_SHOW_AFTER=1
rem A workaround for trees vanishing for a frame (scripts/play.ps1 says more).
set VICTORY_TABLE_TEMPLATES=0
set VICTORY_AMBIENT=0.8
rem The title's own 30 fps cap (0 uncaps, 16.667 for 60).
set VICTORY_FRAME_INTERVAL_MS=33.333

rem The newer, faster ways (what -Safe leaves out).
set VICTORY_THIN=1
set VICTORY_JOIN_PARTS=8
set VICTORY_UPLOAD_AHEAD=1

rem -Fast.
set VICTORY_PORT_GUARD=1
set VICTORY_PORT_JOURNAL=1
set VICTORY_PORT_DESCRIPTORS=1
set VICTORY_PORT_CONSTANTS=1
set VICTORY_CARD_BUFFERS_MIN_MB=1
set VICTORY_UP_QUEUE=1
set VICTORY_JOIN_BARRIERS=1
set VICTORY_WIDE_SPIN=200
set VICTORY_THIN_THREADS=12
set VICTORY_PLACED_ORDER=1
set VICTORY_GPU_ONLY=1
set VICTORY_ASYNC_ALIAS=1
set VICTORY_PIPELINE_WAIT_MS=50
set VICTORY_PIPELINE_BOOK=1
set VICTORY_DSTORAGE_PRIORITY=below
set VICTORY_PICKED_WRITES=2
set VICTORY_PRECISE_BARRIERS=1
set VICTORY_TITLE_CBV_ALIGN=256
set VICTORY_TITLE_RING_PAGES=64
set VICTORY_TITLE_PUMP_RETIRE=1
set VICTORY_TITLE_PUMP_POLL=1
set VICTORY_TITLE_PUMP_WAIT_US=1500
set VICTORY_TITLE_POLL_MID=1
rem The end of each submission on a thread of its own.
set VICTORY_SEND_STAGE=1
set VICTORY_TITLE_SUBMIT_MERGE=1
rem (VICTORY_INDIRECT_BATCH_WIDE, VICTORY_CLAMP_SCAN and VICTORY_JOIN_SEND: only with the
rem software page table, "victory-play.cmd softpages", which sets them.)
set "VICTORY_INDIRECT_BATCH_WIDE="
set "VICTORY_CLAMP_SCAN="
set "VICTORY_JOIN_SEND="
rem Device-removed data kept to the faulting address (diagnostics builds).
set VICTORY_D3D12_DRED=faults

rem -Stream.
set VICTORY_TITLE_STREAM_RING=32
set VICTORY_TITLE_TEX_JOB_CAPS=2

rem The streaming path of 2026-11-27 11:55 (docs/streaming-paths.md): the software
rem page table off. "victory-play.cmd softpages" (scripts\play.ps1 -SoftPages) turns the
rem table on, with the five switches it is played with.
set "VICTORY_SOFT_PAGES="
set "VICTORY_SOFT_TITLE_MAPS="
set "VICTORY_SOFT_WRITE_PAGES="
