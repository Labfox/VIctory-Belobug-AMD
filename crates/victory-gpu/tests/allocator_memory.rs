//! What the host driver's command memory costs the process, measured: the
//! private bytes and the write-combined bytes in our address space (where
//! the driver keeps command buffers the card reads) before and after making
//! command allocators and lists, recording into them, resetting them and
//! letting them go.
//!
//! Run by hand on the PC whose driver is in question (it is no check, and
//! it needs a card):
//! `cargo test -p victory-gpu --test allocator_memory -- --ignored --nocapture`
//!
//! The numbers say what a host list's allocator holds after its largest
//! recording (an allocator keeps its memory through `Reset`), which is what
//! the memory line's "command memory" estimate and the trimming of idle
//! allocators (`VICTORY_LIST_TRIM`) go by.
#![cfg(windows)]

use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Direct3D12::*;

/// The PC's commit charge in bytes (other programs move it too: only large
/// steps say anything).
fn system_commit() -> u64 {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: plain data the call fills in.
    let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    m.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: a sized structure.
    unsafe { GlobalMemoryStatusEx(&mut m) };
    m.ullTotalPageFile - m.ullAvailPageFile
}

/// The process's private bytes, and the committed bytes of its private
/// write-combined regions.
fn memory() -> (u64, u64) {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_PRIVATE, MEMORY_BASIC_INFORMATION, PAGE_WRITECOMBINE, VirtualQuery,
    };
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS {
        cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..Default::default()
    };
    // SAFETY: our own process and a sized structure.
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) };
    let mut combined = 0u64;
    let mut at = 0usize;
    loop {
        // SAFETY: plain data filled in by the query.
        let mut m: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a valid out pointer of the right size.
        if unsafe { VirtualQuery(at as *const _, &mut m, size_of_val(&m)) } == 0 {
            break;
        }
        if m.State == MEM_COMMIT && m.Type == MEM_PRIVATE && m.Protect & PAGE_WRITECOMBINE != 0 {
            combined += m.RegionSize as u64;
        }
        let next = (m.BaseAddress as usize).saturating_add(m.RegionSize);
        if next <= at {
            break;
        }
        at = next;
    }
    (c.PagefileUsage as u64, combined)
}

/// Prints what changed since `before` (per object if `per` > 0) and returns
/// the new reading.
fn step(what: &str, before: (u64, u64), per: u64) -> (u64, u64) {
    let now = memory();
    let mb = |v: i64| v as f64 / (1 << 20) as f64;
    let (private, combined) = (
        now.0 as i64 - before.0 as i64,
        now.1 as i64 - before.1 as i64,
    );
    if per > 0 {
        eprintln!(
            "{what}: private {:+.1} MB, write-combined {:+.1} MB; each of {per}: {:+.0} KB private, {:+.0} KB write-combined",
            mb(private),
            mb(combined),
            private as f64 / 1024.0 / per as f64,
            combined as f64 / 1024.0 / per as f64
        );
    } else {
        eprintln!(
            "{what}: private {:+.1} MB, write-combined {:+.1} MB",
            mb(private),
            mb(combined)
        );
    }
    now
}

/// Records `commands` cheap commands (root constants and UAV barriers on
/// no resource: commands the card reads, nothing it runs).
///
/// # Safety
/// `list` is open.
unsafe fn record(list: &ID3D12GraphicsCommandList, commands: u32) {
    let barrier = D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                pResource: std::mem::ManuallyDrop::new(None),
            }),
        },
    };
    for i in 0..commands {
        // SAFETY: an open list; a barrier on no resource is valid.
        unsafe {
            if i % 2 == 0 {
                list.ResourceBarrier(std::slice::from_ref(&barrier));
            } else {
                list.OMSetStencilRef(i);
            }
        }
    }
}

#[test]
#[ignore = "a measurement for the PC it runs on; needs a card"]
fn command_memory_per_allocator() {
    let mut device: Option<ID3D12Device> = None;
    // SAFETY: plain creation.
    unsafe {
        let _ = D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device);
    }
    let Some(device) = device else {
        eprintln!("no adapter: skipped");
        return;
    };
    const N: u64 = 256;
    let kind = D3D12_COMMAND_LIST_TYPE_DIRECT;
    let mut at = memory();
    // SAFETY: plain object creation and recording on lists this test owns;
    // nothing is ever submitted, so every reset is of a list not executing.
    unsafe {
        let mut pairs: Vec<(ID3D12CommandAllocator, ID3D12GraphicsCommandList)> = (0..N)
            .map(|_| {
                let allocator: ID3D12CommandAllocator =
                    device.CreateCommandAllocator(kind).unwrap();
                let list: ID3D12GraphicsCommandList =
                    device.CreateCommandList(0, kind, &allocator, None).unwrap();
                list.Close().unwrap();
                (allocator, list)
            })
            .collect();
        at = step("made and closed (allocator and list)", at, N);
        for (allocator, list) in &pairs {
            allocator.Reset().unwrap();
            list.Reset(allocator, None).unwrap();
            record(list, 64);
            list.Close().unwrap();
        }
        at = step("recorded 64 commands each (a prelude's size)", at, N);
        for (allocator, list) in &pairs {
            allocator.Reset().unwrap();
            list.Reset(allocator, None).unwrap();
            record(list, 20_000);
            list.Close().unwrap();
        }
        at = step("recorded 20,000 commands each (a title list's size)", at, N);
        for (allocator, list) in &pairs {
            allocator.Reset().unwrap();
            list.Reset(allocator, None).unwrap();
            list.Close().unwrap();
        }
        at = step(
            "reset and closed empty (what an allocator keeps through Reset)",
            at,
            N,
        );
        // Half the allocators let go, their lists kept closed.
        let half: Vec<_> = pairs.drain(..(N / 2) as usize).collect();
        let lists: Vec<ID3D12GraphicsCommandList> =
            half.into_iter().map(|(_, list)| list).collect();
        at = step("half the allocators let go, their lists kept", at, N / 2);
        drop(lists);
        at = step("and those lists let go", at, N / 2);
        // A list on a fresh allocator after its old one went: what a
        // trimmed list costs again on its next recording.
        for (allocator, list) in &mut pairs {
            *allocator = device.CreateCommandAllocator(kind).unwrap();
            list.Reset(&*allocator, None).unwrap();
            record(list, 64);
            list.Close().unwrap();
        }
        at = step(
            "the other half's allocators made anew, 64 commands each",
            at,
            N / 2,
        );
        drop(pairs);
        step("all let go", at, 0);
    }
}

/// Which object holds the command memory, how it grows with a recording,
/// and whether the driver gives it back when the objects go.
#[test]
#[ignore = "a measurement for the PC it runs on; needs a card"]
fn command_memory_holder() {
    let mut device: Option<ID3D12Device> = None;
    // SAFETY: plain creation.
    unsafe {
        let _ = D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device);
    }
    let Some(device) = device else {
        eprintln!("no adapter: skipped");
        return;
    };
    const N: u64 = 128;
    let kind = D3D12_COMMAND_LIST_TYPE_DIRECT;
    let mut at = memory();
    // SAFETY: as in `command_memory_per_allocator`: nothing is submitted.
    unsafe {
        let allocators: Vec<ID3D12CommandAllocator> = (0..N)
            .map(|_| device.CreateCommandAllocator(kind).unwrap())
            .collect();
        at = step("allocators alone", at, N);
        let shared = &allocators[0];
        let lists: Vec<ID3D12GraphicsCommandList> = (0..N)
            .map(|_| {
                let list: ID3D12GraphicsCommandList =
                    device.CreateCommandList(0, kind, shared, None).unwrap();
                list.Close().unwrap();
                list
            })
            .collect();
        at = step("lists made one after another on one allocator", at, N);
        let big: ID3D12GraphicsCommandList = device
            .CreateCommandList(0, kind, &allocators[1], None)
            .unwrap();
        for _ in 0..8 {
            record(&big, 100_000);
            at = step("100,000 more commands in one list", at, 0);
        }
        big.Close().unwrap();
        drop(big);
        drop(lists);
        drop(allocators);
        at = step("all let go", at, 0);
        std::thread::sleep(std::time::Duration::from_secs(3));
        at = step("three seconds later", at, 0);
        let again: Vec<(ID3D12CommandAllocator, ID3D12GraphicsCommandList)> = (0..N)
            .map(|_| {
                let allocator: ID3D12CommandAllocator =
                    device.CreateCommandAllocator(kind).unwrap();
                let list: ID3D12GraphicsCommandList =
                    device.CreateCommandList(0, kind, &allocator, None).unwrap();
                list.Close().unwrap();
                (allocator, list)
            })
            .collect();
        at = step("as many pairs made again", at, N);
        drop(again);
        let _ = step("let go again", at, 0);
    }
}

/// Whether memory of each heap kind counts toward the process's private
/// bytes and the PC's commit charge: 1 GiB of buffers of each.
#[test]
#[ignore = "a measurement for the PC it runs on; needs a card"]
fn commit_by_heap_kind() {
    let mut device: Option<ID3D12Device> = None;
    // SAFETY: plain creation.
    unsafe {
        let _ = D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device);
    }
    let Some(device) = device else {
        eprintln!("no adapter: skipped");
        return;
    };
    let mb = |v: i64| v as f64 / (1 << 20) as f64;
    for (name, kind) in [
        ("card (default)", D3D12_HEAP_TYPE_DEFAULT),
        ("upload", D3D12_HEAP_TYPE_UPLOAD),
        ("read-back", D3D12_HEAP_TYPE_READBACK),
    ] {
        let (before, commit) = (memory(), system_commit());
        let state = match kind {
            D3D12_HEAP_TYPE_UPLOAD => D3D12_RESOURCE_STATE_GENERIC_READ,
            D3D12_HEAP_TYPE_READBACK => D3D12_RESOURCE_STATE_COPY_DEST,
            _ => D3D12_RESOURCE_STATE_COMMON,
        };
        let buffers: Vec<ID3D12Resource> = (0..16)
            .map(|_| {
                let mut made: Option<ID3D12Resource> = None;
                // SAFETY: plain creation of a buffer.
                unsafe {
                    device
                        .CreateCommittedResource(
                            &D3D12_HEAP_PROPERTIES {
                                Type: kind,
                                ..Default::default()
                            },
                            D3D12_HEAP_FLAG_NONE,
                            &D3D12_RESOURCE_DESC {
                                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                                Width: 64 << 20,
                                Height: 1,
                                DepthOrArraySize: 1,
                                MipLevels: 1,
                                SampleDesc:
                                    windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC {
                                        Count: 1,
                                        Quality: 0,
                                    },
                                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                                ..Default::default()
                            },
                            state,
                            None,
                            &mut made,
                        )
                        .unwrap();
                }
                made.unwrap()
            })
            .collect();
        let (after, commit_after) = (memory(), system_commit());
        eprintln!(
            "1 GiB of {name} buffers: private {:+.0} MB, write-combined {:+.0} MB, the PC's commit {:+.0} MB",
            mb(after.0 as i64 - before.0 as i64),
            mb(after.1 as i64 - before.1 as i64),
            mb(commit_after as i64 - commit as i64)
        );
        drop(buffers);
    }
    // Textures in the card's own memory: committed ones, and heaps of the
    // kind the texture blocks are (`crate::pool`).
    let (before, commit) = (memory(), system_commit());
    let textures: Vec<ID3D12Resource> = (0..16)
        .map(|_| {
            let mut made: Option<ID3D12Resource> = None;
            // SAFETY: plain creation of a texture.
            unsafe {
                device
                    .CreateCommittedResource(
                        &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                        D3D12_HEAP_FLAG_NONE,
                        &D3D12_RESOURCE_DESC {
                            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                            Width: 4096,
                            Height: 2048,
                            DepthOrArraySize: 1,
                            MipLevels: 1,
                            Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R16G16B16A16_FLOAT,
                            SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                            ..Default::default()
                        },
                        D3D12_RESOURCE_STATE_COMMON,
                        None,
                        &mut made,
                    )
                    .unwrap();
            }
            made.unwrap()
        })
        .collect();
    let (after, commit_after) = (memory(), system_commit());
    eprintln!(
        "1 GiB of committed textures in the card's memory: private {:+.0} MB, write-combined {:+.0} MB, the PC's commit {:+.0} MB",
        mb(after.0 as i64 - before.0 as i64),
        mb(after.1 as i64 - before.1 as i64),
        mb(commit_after as i64 - commit as i64)
    );
    drop(textures);
    let (before, commit) = (memory(), system_commit());
    let heaps: Vec<ID3D12Heap> = (0..32)
        .map(|_| {
            let mut made: Option<ID3D12Heap> = None;
            // SAFETY: plain creation of a heap.
            unsafe {
                device
                    .CreateHeap(
                        &D3D12_HEAP_DESC {
                            SizeInBytes: 32 << 20,
                            Properties: D3D12_HEAP_PROPERTIES {
                                Type: D3D12_HEAP_TYPE_DEFAULT,
                                ..Default::default()
                            },
                            Alignment: 0,
                            Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES,
                        },
                        &mut made,
                    )
                    .unwrap();
            }
            made.unwrap()
        })
        .collect();
    let (after, commit_after) = (memory(), system_commit());
    eprintln!(
        "1 GiB of texture heaps of 32 MiB in the card's memory: private {:+.0} MB, write-combined {:+.0} MB, the PC's commit {:+.0} MB",
        mb(after.0 as i64 - before.0 as i64),
        mb(after.1 as i64 - before.1 as i64),
        mb(commit_after as i64 - commit as i64)
    );
    drop(heaps);
}
