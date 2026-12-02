//! Pictures of the overlay for review: each tab of the menu with the HUD,
//! drawn by the painter on the card over a stand-in for a game frame and
//! read back (`VICTORY_OVERLAY_SHOTS=<folder>`: written there as PNG;
//! unset, only drawn and checked). Diagnostics builds (the PNG writer is
//! the frame saver's).

use egui::{Color32, Pos2, Rect, pos2, vec2};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use super::paint::Painter;
use super::ui::{self, MenuState, Tab};
use crate::host::{Host, transition};

/// One egui pass: a context and what it builds.
type Pass<'a> = (&'a egui::Context, &'a mut dyn FnMut(&egui::Context));

/// Draws the passes, in turn, on a `width` x `height` target and reads it
/// back as RGB.
fn render(host: &Host, (width, height): (u32, u32), passes: &mut [Pass<'_>]) -> Vec<u8> {
    let format = DXGI_FORMAT_R8G8B8A8_UNORM;
    let target = {
        let mut resource = None;
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: u64::from(width),
            Height: height,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            ..Default::default()
        };
        // SAFETY: a plain creation.
        unsafe {
            host.device
                .CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    D3D12_RESOURCE_STATE_RENDER_TARGET,
                    None,
                    &mut resource,
                )
                .unwrap();
        }
        resource.unwrap()
    };
    let list = host.new_list().unwrap();
    let pitch = (width * 4).next_multiple_of(256);
    let read = host.read_back_buffer(u64::from(pitch) * u64::from(height)).unwrap();
    let mut painters = Vec::new();
    // SAFETY: an open list, live resources.
    unsafe { list.list.ClearRenderTargetView(host.rtv(Some(&target), None), &[0.0, 0.0, 0.0, 1.0], None) };
    for (ctx, build) in passes.iter_mut() {
        let mut painter = Painter::new(&host.device).unwrap();
        let ppp = super::pixels_per_point(height, 1.0);
        let points = vec2(width as f32 / ppp, height as f32 / ppp);
        let mut set = Vec::new();
        let mut output = None;
        // The first passes of egui measure; animations have no time.
        for i in 0..3 {
            let mut raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, points)),
                time: Some(f64::from(i) * 0.5),
                ..Default::default()
            };
            raw.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(ppp);
            let mut out = ctx.run(raw, |ctx| build(ctx));
            set.append(&mut out.textures_delta.set);
            output = Some(out);
        }
        let output = output.unwrap();
        let primitives = ctx.tessellate(output.shapes, output.pixels_per_point);
        painter.set_textures(host, &list, &egui::TexturesDelta { set, free: Vec::new() });
        painter.paint(host, 0, &list, &target, format, (width, height), ppp, &primitives).unwrap();
        painters.push(painter);
    }
    // SAFETY: as above.
    unsafe {
        list.list.ResourceBarrier(&[transition(&target, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
        let to = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(&read),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: 0,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: format, Width: width, Height: height, Depth: 1, RowPitch: pitch },
                },
            },
        };
        let from = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(&target),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
        };
        list.list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
    }
    list.close();
    host.execute(&[&list]);
    drop(painters);
    let mut mapped = std::ptr::null_mut();
    // SAFETY: a read-back buffer the card has finished writing.
    unsafe {
        host.device.GetDeviceRemovedReason().unwrap();
        read.Map(0, None, Some(&mut mapped)).unwrap();
        let rows = std::slice::from_raw_parts(mapped.cast::<u8>(), (pitch * height) as usize);
        let mut rgb = Vec::with_capacity((width * height * 3) as usize);
        for y in 0..height as usize {
            for p in rows[y * pitch as usize..][..width as usize * 4].chunks_exact(4) {
                rgb.extend_from_slice(&p[..3]);
            }
        }
        read.Unmap(0, None);
        rgb
    }
}

/// A stand-in for a frame of the game at dusk: a sky from violet to the
/// sunset's orange, a dark sea of buildings, a road's glow.
fn backdrop(ctx: &egui::Context) {
    let painter = ctx.layer_painter(egui::LayerId::background());
    let r = ctx.content_rect();
    let mut mesh = egui::Mesh::default();
    let stops = [
        (0.0, Color32::from_rgb(38, 30, 84)),
        (0.35, Color32::from_rgb(132, 64, 128)),
        (0.58, Color32::from_rgb(236, 122, 92)),
        (0.62, Color32::from_rgb(70, 40, 60)),
        (1.0, Color32::from_rgb(16, 14, 24)),
    ];
    for (i, (t, color)) in stops.iter().enumerate() {
        let y = r.top() + r.height() * t;
        mesh.colored_vertex(pos2(r.left(), y), *color);
        mesh.colored_vertex(pos2(r.right(), y), *color);
        if i > 0 {
            let b = (2 * i) as u32;
            mesh.add_triangle(b - 2, b - 1, b);
            mesh.add_triangle(b - 1, b + 1, b);
        }
    }
    painter.add(egui::Shape::mesh(mesh));
    // Buildings against the sky.
    let ground = r.top() + r.height() * 0.6;
    let mut x = r.left();
    let mut seed = 7u32;
    while x < r.right() {
        seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        let w = 30.0 + (seed >> 16) as f32 % 70.0;
        let h = 20.0 + (seed >> 8) as f32 % 160.0;
        painter.rect_filled(Rect::from_min_max(pos2(x, ground - h), pos2(x + w, ground + 2.0)), 0.0, Color32::from_rgb(22, 18, 34));
        x += w + 2.0;
    }
    painter.rect_filled(Rect::from_min_max(pos2(r.left(), r.bottom() - 120.0), r.max), 0.0, Color32::from_rgb(30, 24, 36));
}

#[test]
fn every_tab_is_drawn_and_written() {
    let Some(host) = crate::host::host() else {
        eprintln!("skipping the overlay's pictures: no D3D12 device");
        return;
    };
    let folder = std::env::var_os("VICTORY_OVERLAY_SHOTS").map(std::path::PathBuf::from);
    let stats = ui::tests::sample_stats();
    super::feed::publish_title_settings(
        [
            ("ambientLightingQuality", 1),
            ("directionalShadowQuality", 0),
            ("globalIlluminationQuality", 0),
            ("localShadowQuality", 2),
            ("reflectionQuality", 0),
            ("textureQuality", 0),
            ("volumetricsQuality", 0),
            ("treeQuality", 0),
            ("imposterQuality", 1),
            ("waterQuality", 0),
        ]
        .into_iter()
        .map(|(name, value)| super::feed::TitleKnob { name, value, start: value, max: 7 })
        .collect(),
        Ok(()),
        (5_412, Some(0.0)),
    );
    super::feed::publish(
        "Streaming",
        vec![
            ("Title frames".into(), "31.2 a second".into()),
            ("Texture level pool".into(), "1840 MB in use of 2048 MB".into()),
            ("Batch ring".into(), "9.4 begun/s, at most 14 in flight".into()),
        ],
    );
    let (width, height) = (1920, 1080);
    for (tab, name) in [
        (Tab::Stats, "stats"),
        (Tab::Lighting, "lighting"),
        (Tab::Switches, "switches"),
        (Tab::Diagnostics, "tools"),
        (Tab::Title, "game-settings"),
    ] {
        let back = egui::Context::default();
        let front = egui::Context::default();
        ui::apply_style(&front);
        front.style_mut(|s| s.animation_time = 0.0);
        let mut state = MenuState { tab, ..Default::default() };
        if tab == Tab::Title {
            state.title_edits.push(("directionalShadowQuality", 3));
        }
        let mut draw_back = |ctx: &egui::Context| backdrop(ctx);
        let mut draw_front = |ctx: &egui::Context| {
            ui::hud(ctx, &stats);
            let mut actions = Vec::new();
            ui::menu(ctx, &stats, &mut state, true, &mut actions);
        };
        let rgb = render(host, (width, height), &mut [(&back, &mut draw_back), (&front, &mut draw_front)]);
        // The centered menu's dusk-plum backdrop covers the middle of the frame
        // (clearly darker/cooler than the bright sunset sky behind it).
        let at = |x: u32, y: u32| {
            let i = ((y * width + x) * 3) as usize;
            [rgb[i], rgb[i + 1], rgb[i + 2]]
        };
        let menu = at(width / 2, height / 2);
        assert!(menu[0] < 180 && menu[1] < 120 && menu[2] < 160, "the menu's dusk-plum backdrop at {menu:?}");
        if let Some(folder) = &folder {
            std::fs::create_dir_all(folder).unwrap();
            let path = folder.join(format!("overlay-{name}.png"));
            std::fs::write(&path, crate::capture::png(width, height, &rgb)).unwrap();
            eprintln!("written {}", path.display());
        }
    }
}

/// The startup card over the black screen of the title's loading: a warm
/// start preparing its shaders, a first start compiling pipelines, and the
/// title reading its data.
#[test]
fn the_startup_card_is_drawn_and_written() {
    let Some(host) = crate::host::host() else {
        eprintln!("skipping the startup card's pictures: no D3D12 device");
        return;
    };
    let folder = std::env::var_os("VICTORY_OVERLAY_SHOTS").map(std::path::PathBuf::from);
    let (width, height) = (1920, 1080);
    let warm = ui::Startup {
        elapsed: 2.4,
        shaders: (1_187, 3),
        shaders_per_s: 640.0,
        early: (2_950, 4_112),
        pipelines_ready: 2_310,
        making: 6,
        data: 180_000_000,
        data_per_s: 74e6,
        draws: 12,
        opacity: 1.0,
        ..Default::default()
    };
    let cold = ui::Startup { elapsed: 74.0, shaders: (40, 3_820), making: 1_204, pipelines_ready: 1_930, compiled: 1_400, ..warm.clone() };
    let loading = ui::Startup { elapsed: 14.0, shaders_per_s: 0.0, making: 0, pipelines_ready: 4_112, data: 6_400_000_000, data_per_s: 512e6, ..warm.clone() };
    for (name, card) in [("startup-warm", warm), ("startup-first", cold), ("startup-loading", loading)] {
        let front = egui::Context::default();
        ui::apply_style(&front);
        let mut draw_front = |ctx: &egui::Context| ui::startup_card(ctx, &card);
        let rgb = render(host, (width, height), &mut [(&front, &mut draw_front)]);
        let at = |x: u32, y: u32| {
            let i = ((y * width + x) * 3) as usize;
            [rgb[i], rgb[i + 1], rgb[i + 2]]
        };
        assert_eq!(at(10, 10), [0, 0, 0], "the rest of the screen is left");
        assert_eq!(at(width / 2, height - 10), [0, 0, 0], "nothing in the lower middle");
        let lit = (width * 3 / 4..width).flat_map(|x| (0..height / 4).map(move |y| (x, y))).filter(|&(x, y)| at(x, y)[0] > 120).count();
        assert!(lit > 300, "the card is drawn in the top right corner: {lit} bright pixels");
        if let Some(folder) = &folder {
            std::fs::create_dir_all(folder).unwrap();
            let path = folder.join(format!("overlay-{name}.png"));
            std::fs::write(&path, crate::capture::png(width, height, &rgb)).unwrap();
            eprintln!("written {}", path.display());
        }
    }
}
