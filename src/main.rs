//! An infinite canvas of cards: a live bevy viewport, a commit list, and
//! the selected commit's diff.
//!
//! The minimal-canvas sibling of the fork's `infinite`_`canvas` example:
//! cards live in canvas space, are panned (scroll) and zoomed (ctrl+scroll,
//! around the cursor). No texture windows, no culling — just layout.
//!
//! The bevy card comes from the `bevy-viewport` library crate: a headless
//! bevy app rendering on gpui's own wgpu device, shown zero-copy through
//! the fork's surface element. Drag orbits the camera, scroll on the card
//! zooms it, and the render target tracks the card's painted size.
//!
//! The git cards (libgit2) show the host repository's history: click a
//! commit to see its diff on the right.

use std::sync::{Arc, Mutex};

use bevy::prelude::*;
use gpui::{
    prelude::*,
    div, px, App, AppContext, Application, Bounds, ClickEvent, Context, IntoElement, ParentElement,
    Pixels, Point, Render, SharedString, Styled, Window, WindowBounds, WindowOptions, rgb, size,
};
use gpui_wgpu::{GpuContext, GpuContextConfig, wgpu};

mod git;
use git::GitLog;

/// Card layout in canvas space: x, y, w, h.
const BEVY_CARD: (f32, f32, f32, f32) = (40.0, 60.0, 520.0, 360.0);
const COMMITS_CARD: (f32, f32, f32, f32) = (600.0, 60.0, 260.0, 520.0);
const DIFF_CARD: (f32, f32, f32, f32) = (900.0, 60.0, 500.0, 620.0);

fn main() {
    let _ = env_logger::try_init();

    let config = GpuContextConfig::default().with_all_adapter_features(true);
    // r600 (pre-GCN AMD, GL-only): the shared device must hide the storage
    // buffers the driver reports for compute/fragment but cannot provide in
    // the vertex stage, or bevy's pipelines fail at creation. Auto-detected;
    // R600_COMPAT=1/0 overrides. On modern hardware this is a no-op.
    let config = match r600_compat() {
        true => config.with_constrained_limits(wgpu::Limits {
            max_storage_buffers_per_shader_stage: 0,
            ..Default::default()
        }),
        false => config,
    };
    let gpu_context = GpuContext::new(config);
    let platform = gpui_linux::current_platform_with_gpu(gpu_context.clone());

    let orbit: Arc<Mutex<OrbitState>> = Arc::default();

    Application::with_platform(platform).run(move |cx: &mut App| {
        let bounds = Bounds {
            origin: Default::default(),
            size: size(px(1100.0), px(750.0)),
        };
        let window_handle = cx
            .open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                |_, cx| {
                    let repo_path = std::env::var("REPO_PATH").unwrap_or_else(|_| {
                        "/mnt/data/projects/explorations/vendor/gpui-unofficial".into()
                    });
                    let git = match GitLog::open(std::path::Path::new(&repo_path)) {
                        Ok(log) => Some(log),
                        Err(error) => {
                            eprintln!("git: {error}");
                            None
                        }
                    };
                    let selected = git.as_ref().and_then(|log| {
                        log.commits.first().map(|commit| commit.id.clone())
                    });
                    cx.new(|_| CanvasWindow {
                        viewport: None,
                        git,
                        selected,
                        pan: Point::new(px(30.0), px(30.0)),
                        zoom: 1.0,
                    })
                },
            )
            .expect("failed to open window");

        // The renderer filled the shared context during open_window.
        let viewport = bevy_viewport::Viewport::new(
            &gpu_context,
            bevy_viewport::ViewportOptions {
                r600_compat: r600_compat(),
            },
            |app| {
                app.insert_resource(SharedOrbit(orbit.clone()));
                app.add_systems(Startup, setup_stress_scene);
                app.add_systems(Update, orbit_camera);
            },
        )
        .expect("failed to build bevy viewport");

        {
            let orbit = orbit.clone();
            viewport.on_input(move |event| match event {
                bevy_viewport::InputEvent::Drag { dx, dy } => {
                    let mut orbit = orbit.lock().unwrap();
                    orbit.yaw -= dx * 0.01;
                    orbit.pitch = (orbit.pitch + dy * 0.01).clamp(-1.45, 1.45);
                }
                bevy_viewport::InputEvent::Scroll { dy } => {
                    let mut orbit = orbit.lock().unwrap();
                    let factor = (-dy / 300.0).exp();
                    orbit.distance = (orbit.distance * factor).clamp(1.5, 30.0);
                }
                _ => {}
            });
        }

        window_handle
            .update(cx, |this: &mut CanvasWindow, _window, _cx| {
                this.viewport = Some(viewport);
            })
            .unwrap();

        cx.activate(true);
    });
}

/// Detects a pre-GCN AMD GPU on the GL backend (Mesa r600, TeraScale
/// family names). R600_COMPAT=1/0 overrides the detection.
fn r600_compat() -> bool {
    use std::sync::OnceLock;
    static DETECTED: OnceLock<bool> = OnceLock::new();
    if let Ok(forced) = std::env::var("R600_COMPAT") {
        return forced == "1" || forced.eq_ignore_ascii_case("true");
    }
    *DETECTED.get_or_init(|| {
        // A throwaway headless instance is fine for detection: we only
        // enumerate adapter names, never create devices.
        let instance = gpui_wgpu::WgpuContext::headless_instance();
        const TERASCALE: [&str; 11] = [
            "CEDAR", "PALM", "REDWOOD", "JUNIPER", "CYPRESS", "HEMLOCK", "BARTS", "TURKS",
            "CAICOS", "SUMO", "CAULFIELD",
        ];
        gpui::block_on(instance.enumerate_adapters(wgpu::Backends::GL))
            .iter()
            .any(|adapter| {
                let name = adapter.get_info().name.to_uppercase();
                TERASCALE.iter().any(|family| name.contains(family))
            })
    })
}

// ---------------------------------------------------------------------------
// the canvas view
// ---------------------------------------------------------------------------

struct CanvasWindow {
    viewport: Option<bevy_viewport::Viewport>,
    git: Option<GitLog>,
    selected: Option<String>,
    pan: Point<Pixels>,
    zoom: f32,
}

impl CanvasWindow {
    fn card_bounds(&self, (x, y, w, h): (f32, f32, f32, f32)) -> Bounds<Pixels> {
        Bounds {
            origin: Point::new(px(x * self.zoom) + self.pan.x, px(y * self.zoom) + self.pan.y),
            size: size(px(w * self.zoom), px(h * self.zoom)),
        }
    }
}

impl Render for CanvasWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The viewport element pumps bevy on paint; keep frames coming so
        // the scene animates and clicks repaint.
        window.request_animation_frame();
        let bevy_screen_bounds = self.card_bounds(BEVY_CARD);

        let mut root = div()
            .id("canvas")
            .size_full()
            .overflow_hidden()
            .bg(rgb(0x11111b))
            // Scroll: ctrl+zoom around cursor, plain scroll pans — except
            // over the bevy card, where plain scroll zooms the camera (the
            // viewport element's own handler does that).
            .on_scroll_wheel(cx.listener(
                move |this: &mut Self, event: &gpui::ScrollWheelEvent, _, cx| {
                    let delta = event.delta.pixel_delta(px(20.0));
                    if event.modifiers.control {
                        let old_zoom = this.zoom;
                        this.zoom =
                            (old_zoom * 1.1f32.powf(delta.y.as_f32() / 20.0)).clamp(0.2, 4.0);
                        let cursor = event.position;
                        let canvas_point = (cursor - this.pan) / old_zoom;
                        this.pan = cursor - canvas_point * this.zoom;
                    } else if bevy_screen_bounds.contains(&event.position) {
                        return; // camera zoom, handled by the viewport
                    } else {
                        this.pan = this.pan + delta;
                    }
                    cx.notify();
                },
            ));

        // Bevy viewport card.
        if let Some(viewport) = self.viewport.as_ref() {
            let bounds = self.card_bounds(BEVY_CARD);
            root = root.child(
                div()
                    .absolute()
                    .left(bounds.origin.x)
                    .top(bounds.origin.y)
                    .w(bounds.size.width)
                    .h(bounds.size.height)
                    .rounded_md()
                    .overflow_hidden()
                    .border_1()
                    .border_color(rgb(0x45475a))
                    .bg(rgb(0x1a1a28))
                    .child(viewport.element()),
            );
        }

        // Git history cards.
        if self.git.is_some() {
            let list_bounds = self.card_bounds(COMMITS_CARD);
            let diff_bounds = self.card_bounds(DIFF_CARD);

            // Commit list: click selects.
            let mut items = Vec::new();
            if let Some(log) = self.git.as_ref() {
                for commit in &log.commits {
                    let selected = self.selected.as_deref() == Some(commit.id.as_str());
                    let id = commit.id.clone();
                    items.push(
                        div()
                            .id(SharedString::from(format!("commit-{}", commit.id)))
                            .flex()
                            .flex_col()
                            .px_2()
                            .py_1()
                            .rounded_sm()
                            .cursor_pointer()
                            .bg(if selected {
                                rgb(0x45475a)
                            } else {
                                rgb(0x1e1e2e)
                            })
                            .hover(move |style| {
                                if selected {
                                    style
                                } else {
                                    style.bg(rgb(0x313244))
                                }
                            })
                            .on_click({
                                let id = id.clone();
                                cx.listener(move |this: &mut Self, _: &ClickEvent, _, cx| {
                                    this.selected = Some(id.clone());
                                    cx.notify();
                                })
                            })
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(0x89b4fa))
                                    .child(commit.short.clone()),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(0xcdd6f4))
                                    .child(commit.subject.clone()),
                            ),
                    );
                }
            }

            root = root
                .child(
                    div()
                        .absolute()
                        .left(list_bounds.origin.x)
                        .top(list_bounds.origin.y)
                        .w(list_bounds.size.width)
                        .h(list_bounds.size.height)
                        .flex()
                        .flex_col()
                        .rounded_md()
                        .border_1()
                        .border_color(rgb(0x313244))
                        .bg(rgb(0x181825))
                        .overflow_hidden()
                        .child(
                            div().p_2().child(
                                div().text_xs().text_color(rgb(0xa6adc8)).child(
                                    self.git.as_ref().map_or_else(
                                        || "commits".to_string(),
                                        |log| format!("commits ({})", log.commits.len()),
                                    ),
                                ),
                            ),
                        )
                        .child(
                            div()
                                .id("commit-list")
                                .flex_1()
                                .min_h_0()
                                .overflow_y_scroll()
                                .children(items),
                        ),
                )
                // Diff card for the selected commit.
                .child({
                    let diff_view = self
                        .git
                        .as_mut()
                        .zip(self.selected.clone())
                        .and_then(|(log, selected)| log.diff(&selected).cloned());
                    let (header, files) = match diff_view {
                        Some(diff) => (
                            format!("{} · {} · {}", diff.short, diff.subject, diff.author),
                            diff.files,
                        ),
                        None => ("select a commit".into(), Vec::new()),
                    };
                    let mut content = div().id("diff-content").flex().flex_col().gap_2().p_2();
                    for file in files {
                        content = content.child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_0()
                                .pb_2()
                                .border_b_1()
                                .border_color(rgb(0x313244))
                                .child(
                                    div().text_xs().text_color(rgb(0xf9e2af)).child(format!(
                                        "{}  +{} −{}",
                                        file.path, file.added, file.removed
                                    )),
                                )
                                .children(file.lines.iter().map(|(added, text)| {
                                    div()
                                        .text_xs()
                                        .text_color(if *added {
                                            rgb(0xa6e3a1)
                                        } else {
                                            rgb(0xf38ba8)
                                        })
                                        .child(format!(
                                            "{} {text}",
                                            if *added { "+" } else { "-" }
                                        ))
                                }))
                                .when(file.truncated, |card| {
                                    card.child(
                                        div().text_xs().text_color(rgb(0x6c7086)).child("…"),
                                    )
                                }),
                        );
                    }
                    div()
                        .absolute()
                        .left(diff_bounds.origin.x)
                        .top(diff_bounds.origin.y)
                        .w(diff_bounds.size.width)
                        .h(diff_bounds.size.height)
                        .flex()
                        .flex_col()
                        .rounded_md()
                        .border_1()
                        .border_color(rgb(0x313244))
                        .bg(rgb(0x181825))
                        .overflow_hidden()
                        .child(
                            div()
                                .px_2()
                                .py_2()
                                .text_xs()
                                .text_color(rgb(0xa6adc8))
                                .child(header),
                        )
                        .child(
                            div()
                                .id("diff-scroll")
                                .flex_1()
                                .min_h_0()
                                .overflow_y_scroll()
                                .child(content),
                        )
                });
        }

        let frame_ms = self
            .viewport
            .as_ref()
            .map_or(0.0, |v| v.last_update_ms());
        root.child(
            div()
                .absolute()
                .top_2()
                .left_2()
                .px_2()
                .py_1()
                .rounded_sm()
                .bg(rgb(0x313244))
                .text_xs()
                .text_color(rgb(0xcdd6f4))
                .child(format!(
                    "{} cubes · bevy {:.1} ms · zoom {:.2} · scroll: pan · ctrl+scroll: zoom · drag card: orbit",
                    stress_count(),
                    frame_ms,
                    self.zoom,
                )),
        )
    }
}

// ---------------------------------------------------------------------------
// bevy scene and camera (app-side; registered via Viewport::new configure)
// ---------------------------------------------------------------------------

/// Camera orbit, shared between the input handler and the camera system.
#[derive(Clone, Copy, Default)]
struct OrbitState {
    yaw: f32,
    pitch: f32,
    distance: f32,
}

#[derive(Resource, Clone)]
struct SharedOrbit(Arc<Mutex<OrbitState>>);

/// Number of cubes for the stress scene (STRESS env; 0 disables the grid
/// and falls back to the single demo cube).
fn stress_count() -> usize {
    std::env::var("STRESS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(256)
}

/// many_cubes-inspired stress scene: a 3D grid of N colored cubes. Static
/// on purpose — the stress is draw calls and culling, not animation.
///
/// The clear color is transparent and tonemapping is off, so the scene
/// floats over whatever is behind the window: the surface element carries
/// the alpha channel through to the compositor.
fn setup_stress_scene(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    mut orbit: ResMut<SharedOrbit>,
) {
    use bevy::core_pipeline::tonemapping::Tonemapping;

    // Fully transparent background — desktop shows through the viewport.
    commands.insert_resource(ClearColor(Color::srgba(0.0, 0.0, 0.0, 0.0)));

    let count = stress_count();
    let side = (count as f32).cbrt().ceil().max(1.0);
    let spacing = 1.2;

    // Camera framed on the grid; input still orbits/zooms from here.
    let mut orbit = orbit.0.lock().unwrap();
    orbit.distance = side * spacing * 1.5;

    commands.spawn((
        Camera3d::default(),
        Camera::default(),
        Tonemapping::None,
        Transform::IDENTITY,
    ));
    commands.spawn((
        DirectionalLight {
            shadow_maps_enabled: false,
            ..default()
        },
        Transform::from_xyz(3.0, 6.0, 2.0).looking_at(Vec3::ZERO, Vec3::Y),
    ));

    // Deterministic per-cube variation (many_cubes uses ChaCha; a plain
    // LCG keeps it dependency-free).
    let mut rng = 0x2545F4914F6CDD1Du64;
    let mut next = move || {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        rng
    };

    let mesh = meshes.add(Cuboid::from_length(1.0));
    let half = (side - 1.0) * spacing * 0.5;
    let mut spawned = 0usize;
    'grid: for x in 0..side as usize {
        for y in 0..side as usize {
            for z in 0..side as usize {
                if spawned >= count {
                    break 'grid;
                }
                let (r, g, b) = (
                    0.3 + (next() % 1000) as f32 / 1000.0 * 0.7,
                    0.3 + (next() % 1000) as f32 / 1000.0 * 0.7,
                    0.3 + (next() % 1000) as f32 / 1000.0 * 0.7,
                );
                let scale = 0.15 + (next() % 1000) as f32 / 1000.0 * 0.25;
                commands.spawn((
                    Mesh3d(mesh.clone()),
                    MeshMaterial3d(materials.add(StandardMaterial {
                        base_color: Color::srgb(r, g, b),
                        reflectance: 0.1,
                        ..default()
                    })),
                    Transform::from_xyz(
                        x as f32 * spacing - half,
                        y as f32 * spacing - half,
                        z as f32 * spacing - half,
                    )
                    .with_scale(Vec3::splat(scale)),
                ));
                spawned += 1;
            }
        }
    }
}

fn orbit_camera(orbit: Res<SharedOrbit>, mut cameras: Query<&mut Transform, With<Camera3d>>) {
    let orbit = orbit.0.lock().unwrap();
    let (sy, cy) = orbit.yaw.sin_cos();
    let (sp, cp) = orbit.pitch.sin_cos();
    let position = Vec3::new(cp * sy, sp, cp * cy) * orbit.distance;
    for mut transform in &mut cameras {
        *transform = Transform::from_translation(position).looking_at(Vec3::ZERO, Vec3::Y);
    }
}
