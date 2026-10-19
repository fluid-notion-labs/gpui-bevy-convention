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
use gpui::uniform_list;

/// Card layout in canvas space: x, y, w, h.
const BEVY_CARD: (f32, f32, f32, f32) = (40.0, 40.0, 380.0, 300.0);
const DIFF_CARD: (f32, f32, f32, f32) = (40.0, 40.0, 740.0, 660.0);
/// Sidebar width for the commit list.
const SIDEBAR_WIDTH: f32 = 280.0;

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
                    let commits = git.as_ref().map_or_else(Vec::new, |log| log.commits.clone());
                    cx.new(|_| CanvasWindow {
                        viewport: None,
                        git,
                        commits: std::sync::Arc::new(commits),
                        selected,
                        diff_rows: None,
                        pan: Point::new(px(30.0), px(30.0)),
                        zoom: 1.0,
                    })
                },
            )
            .expect("failed to open window");

        // The bevy viewport is the original showcase; hidden by default —
        // set SHOW_BEVY=1 to get the cube card back on the canvas.
        if std::env::var("SHOW_BEVY").is_err() {
            cx.activate(true);
            return;
        }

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
// the app view: commit sidebar | infinite canvas | diff pane
// ---------------------------------------------------------------------------

/// One visual row in the diff pane. All rows share a fixed height so the
/// list can virtualize.
#[derive(Clone)]
enum DiffRow {
    Header { path: String, added: usize, removed: usize },
    Line { added: bool, text: String },
    Truncated,
}

const ROW_HEIGHT: f32 = 18.0;
const COMMIT_ROW_HEIGHT: f32 = 34.0;
const DIFF_PANE_WIDTH: f32 = 480.0;

struct CanvasWindow {
    viewport: Option<bevy_viewport::Viewport>,
    git: Option<GitLog>,
    /// Shared snapshot for the sidebar's uniform_list closure.
    commits: std::sync::Arc<Vec<git::CommitSummary>>,
    selected: Option<String>,
    /// Built diff rows, cached per selected commit.
    diff_rows: Option<(String, std::sync::Arc<Vec<DiffRow>>)>,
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

    /// (Re)builds the diff pane rows when the selection changed.
    fn diff_rows(&mut self) -> std::sync::Arc<Vec<DiffRow>> {
        if let Some(selected) = self.selected.clone() {
            let needs_rebuild = self
                .diff_rows
                .as_ref()
                .map_or(true, |(id, _)| *id != selected);
            if needs_rebuild {
                let diff = self.git.as_mut().and_then(|log| log.diff(&selected).cloned());
                let rows = diff.map(|diff| {
                        let mut rows = Vec::new();
                        for file in &diff.files {
                            rows.push(DiffRow::Header {
                                path: file.path.clone(),
                                added: file.added,
                                removed: file.removed,
                            });
                            for (added, text) in &file.lines {
                                rows.push(DiffRow::Line {
                                    added: *added,
                                    text: text.chars().take(96).collect(),
                                });
                            }
                            if file.truncated {
                                rows.push(DiffRow::Truncated);
                            }
                        }
                        std::sync::Arc::new(rows)
                    })
                    .unwrap_or_default();
                self.diff_rows = Some((selected, rows));
            }
        }
        self.diff_rows
            .as_ref()
            .map(|(_, rows)| rows.clone())
            .unwrap_or_default()
    }
}

impl Render for CanvasWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The viewport element pumps bevy on paint; keep frames coming so
        // the scene animates and clicks repaint.
        window.request_animation_frame();
        let bevy_screen_bounds = self.card_bounds(BEVY_CARD);
        let diff_screen_bounds = self.card_bounds(DIFF_CARD);

        let rows = self.diff_rows();
        let commits = self.commits.clone();
        let selected = self.selected.clone();
        let view = cx.entity();
        let row_count = rows.len();

        // --- left: commit sidebar (virtualized) ---
        let sidebar = div()
            .w(px(SIDEBAR_WIDTH))
            .h_full()
            .flex()
            .flex_col()
            .bg(rgb(0x181825))
            .border_r_1()
            .border_color(rgb(0x313244))
            .child(
                div()
                    .p_2()
                    .text_xs()
                    .text_color(rgb(0xa6adc8))
                    .child(format!("commits ({})", commits.len())),
            )
            .child(
                uniform_list("commit-list", commits.len(), {
                    let commits = commits.clone();
                    let selected = selected.clone();
                    move |range, _, _| {
                        range
                            .map(|i| {
                                let commit = &commits[i];
                                let is_selected =
                                    selected.as_deref() == Some(commit.id.as_str());
                                div()
                                    .id(SharedString::from(format!("commit-{}", commit.id)))
                                    .h(px(COMMIT_ROW_HEIGHT))
                                    .w_full()
                                    .flex()
                                    .flex_col()
                                    .justify_center()
                                    .px_2()
                                    .cursor_pointer()
                                    .bg(if is_selected {
                                        rgb(0x45475a)
                                    } else {
                                        rgb(0x181825)
                                    })
                                    .hover(move |style| {
                                        if is_selected {
                                            style
                                        } else {
                                            style.bg(rgb(0x313244))
                                        }
                                    })
                                    .on_click({
                                        let id = commit.id.clone();
                                        let view = view.clone();
                                        move |_: &ClickEvent, _, cx: &mut gpui::App| {
                                            view.update(cx, |this, cx| {
                                                this.selected = Some(id.clone());
                                                cx.notify();
                                            });
                                        }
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
                                    )
                            })
                            .collect()
                    }
                })
                .flex_1(),
            );

        // --- middle: the infinite canvas ---
        let mut canvas = div()
            .id("canvas")
            .flex_1()
            .h_full()
            .overflow_hidden()
            .bg(rgb(0x11111b))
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
                    } else if diff_screen_bounds.contains(&event.position) {
                        return; // diff list scrolls itself
                    } else {
                        this.pan = this.pan + delta;
                    }
                    cx.notify();
                },
            ));

        // Bevy viewport card.
        if let Some(viewport) = self.viewport.as_ref() {
            let bounds = self.card_bounds(BEVY_CARD);
            canvas = canvas.child(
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

        // HUD.
        let frame_ms = self.viewport.as_ref().map_or(0.0, |v| v.last_update_ms());
        let mut canvas = canvas.child(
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
                .child(if self.viewport.is_some() {
                    format!(
                        "{} cubes · bevy {:.1} ms · zoom {:.2} · scroll: pan · ctrl+scroll: zoom · drag card: orbit",
                        stress_count(),
                        frame_ms,
                        self.zoom,
                    )
                } else {
                    format!("zoom {:.2} · scroll: pan · ctrl+scroll: zoom", self.zoom)
                }),
        );

        // --- diff pane as a card on the canvas (docked feel, but it
        // pans/zooms with the canvas like any other card) ---
        if self.selected.is_some() {
            let bounds = self.card_bounds(DIFF_CARD);
            canvas = canvas.child(
                div()
                    .absolute()
                    .left(bounds.origin.x)
                    .top(bounds.origin.y)
                    .w(bounds.size.width)
                    .h(bounds.size.height)
                    .flex()
                    .flex_col()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(0x313244))
                    .bg(rgb(0x181825))
                    .overflow_hidden()
                    .child({
                        let header = self
                            .git
                            .as_ref()
                            .zip(self.selected.as_ref())
                            .and_then(|(log, id)| {
                                log.commits
                                    .iter()
                                    .find(|c| &c.id == id)
                                    .map(|c| format!("{} · {}", c.short, c.subject))
                            })
                            .unwrap_or_else(|| "select a commit".into());
                        div()
                            .px_2()
                            .py_2()
                            .text_xs()
                            .text_color(rgb(0xa6adc8))
                            .child(header)
                    })
                    .child(
                        uniform_list("diff-rows", row_count, {
                            let rows = rows.clone();
                            move |range, _, _| {
                                range
                                    .map(|i| match &rows[i] {
                                        DiffRow::Header { path, added, removed } => div()
                                            .h(px(ROW_HEIGHT))
                                            .w_full()
                                            .px_2()
                                            .flex()
                                            .items_center()
                                            .border_t_1()
                                            .border_color(rgb(0x313244))
                                            .text_xs()
                                            .line_height(px(ROW_HEIGHT))
                                            .text_color(rgb(0xf9e2af))
                                            .truncate()
                                            .child(format!("{path}  +{added} −{removed}")),
                                        DiffRow::Line { added, text } => div()
                                            .h(px(ROW_HEIGHT))
                                            .w_full()
                                            .px_2()
                                            .flex()
                                            .items_center()
                                            .text_xs()
                                            .line_height(px(ROW_HEIGHT))
                                            .text_color(if *added {
                                                rgb(0xa6e3a1)
                                            } else {
                                                rgb(0xf38ba8)
                                            })
                                            .truncate()
                                            .child(format!(
                                                "{} {text}",
                                                if *added { "+" } else { "-" }
                                            )),
                                        DiffRow::Truncated => div()
                                            .h(px(ROW_HEIGHT))
                                            .w_full()
                                            .px_2()
                                            .flex()
                                            .items_center()
                                            .text_xs()
                                            .line_height(px(ROW_HEIGHT))
                                            .text_color(rgb(0x6c7086))
                                            .child("…"),
                                    })
                                    .collect()
                            }
                        })
                        .flex_1(),
                    ),
            );
        }

        div()
            .id("root")
            .flex()
            .w_full()
            .h_full()
            .bg(rgb(0x11111b))
            .child(sidebar)
            .child(canvas)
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
