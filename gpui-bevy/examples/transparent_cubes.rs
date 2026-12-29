//! A transparent window with a helix of cubes spiraling up over the
//! desktop, plus a small inspector panel (speed, cube count, shape).
//!
//! The whole surface carries alpha: the scene renders with a transparent
//! clear color, and whatever the camera doesn't see through the viewport
//! texture becomes a hole in the window — the compositor shows the
//! desktop behind it.
//!
//! Drag to orbit, scroll to zoom the camera, `w` speeds the spiral up,
//! `s` slows it down. The inspector panel (bottom right) adjusts speed
//! and cube count and switches the shape. When a cube reaches the top
//! of the column it re-enters at the bottom at a random spot.
//!
//! Run with `cargo run -p gpui-bevy --example transparent_cubes`.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use bevy::prelude::*;
use gpui::{
    prelude::*, px, size, App, Application, Bounds, Context, FocusHandle, IntoElement,
    ParentElement, Render, Styled, Window, WindowBounds, WindowOptions,
};
use gpui_wgpu::GpuContext;

use gpui_bevy::{InputEvent, Viewport, ViewportOptions};

fn main() {
    let _ = env_logger::try_init();

    // Empty shared handle: the first window's renderer fills it with an instance
    // bound to the platform's display connection. Read the device back after
    // open_window (Viewport::new below runs after the window opens).
    let gpu_context: GpuContext = Rc::new(RefCell::new(None));
    let platform = gpui_linux::current_platform_with_gpu(gpu_context.clone());

    let orbit = Arc::new(Mutex::new(OrbitState {
        distance: 16.0,
        ..Default::default()
    }));
    let controls = Arc::new(Mutex::new(Controls {
        speed: 1.0,
        target_count: 100,
        shape: Shape::Helix,
        actual_count: 0,
    }));

    Application::with_platform(platform).run(move |cx: &mut App| {
        let bounds = Bounds {
            origin: Default::default(),
            size: size(px(900.0), px(650.0)),
        };
        // v0.3.0 open_window is async (Task<Result<WindowHandle>>): spawn and
        // await it, then build the viewport on the device the renderer filled.
        cx.spawn(async move |cx| {
            let window_controls = controls.clone();
            let window = cx
                .open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(bounds)),
                        ..Default::default()
                    },
                    move |_, cx| {
                        cx.new(move |cx| OverlayView {
                            viewport: None,
                            focus_handle: cx.focus_handle(),
                            controls: window_controls,
                        })
                    },
                )
                .await?;

            let viewport = Viewport::new(&gpu_context, ViewportOptions {}, |app| {
                app.insert_resource(SharedOrbit(orbit.clone()));
                app.insert_resource(SharedControls(controls.clone()));
                app.add_systems(Startup, setup_scene);
                app.add_systems(Update, (orbit_camera, sync_count, update_cubes));
            })?;

            {
                let orbit = orbit.clone();
                viewport.on_input(move |event| match event {
                    InputEvent::Drag { dx, dy } => {
                        let mut orbit = orbit.lock().unwrap();
                        orbit.yaw -= dx * 0.01;
                        orbit.pitch = (orbit.pitch + dy * 0.01).clamp(-1.45, 1.45);
                    }
                    InputEvent::DragStart | InputEvent::DragEnd => {}
                    InputEvent::Scroll { dy } => {
                        let mut orbit = orbit.lock().unwrap();
                        let factor = (-dy / 300.0).exp();
                        orbit.distance = (orbit.distance * factor).clamp(1.5, 30.0);
                    }
                });
            }

            window.update(cx, |view: &mut OverlayView, window, cx| {
                view.viewport = Some(viewport);
                // Keyboard goes to the overlay div.
                view.focus_handle.focus(window, cx);
            })?;

            cx.update(|cx| cx.activate(true));
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    });
}

// --- shared state (gpui panel <-> bevy systems) ---

#[derive(Clone, Copy, PartialEq)]
enum Shape {
    /// The original: cubes rising and spiraling in a column.
    Helix,
    /// Cubes spiral through a funnel: wide and fast at the top.
    Tornado,
}

#[derive(Clone)]
struct Controls {
    speed: f32,
    target_count: usize,
    shape: Shape,
    /// Written back by the bevy side each frame.
    actual_count: usize,
}

#[derive(Clone, Copy, Default)]
struct OrbitState {
    yaw: f32,
    pitch: f32,
    distance: f32,
}

#[derive(Resource, Clone)]
struct SharedOrbit(Arc<Mutex<OrbitState>>);

#[derive(Resource, Clone)]
struct SharedControls(Arc<Mutex<Controls>>);

// --- gpui view ---

struct OverlayView {
    viewport: Option<Viewport>,
    focus_handle: FocusHandle,
    controls: Arc<Mutex<Controls>>,
}

const PANEL_BG: u32 = 0x313244;
const ROW_FG: u32 = 0xcdd6f4;
const DIM_FG: u32 = 0xa6adc8;
const ACCENT: u32 = 0x89b4fa;

impl Render for OverlayView {
    fn render(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        // Keep frames coming so the scene animates.
        window.request_animation_frame();

        let controls = self.controls.lock().unwrap().clone();

        gpui::div()
            .id("overlay")
            .size_full()
            .track_focus(&self.focus_handle)
            .on_key_down({
                let controls = self.controls.clone();
                move |event: &gpui::KeyDownEvent, _, _| {
                    let factor = match event.keystroke.key.as_str() {
                        "w" | "W" => 1.15,
                        "s" | "S" => 1.0 / 1.15,
                        _ => return,
                    };
                    let mut controls = controls.lock().unwrap();
                    controls.speed = (controls.speed * factor).clamp(0.05, 10.0);
                }
            })
            .child(match &self.viewport {
                Some(viewport) => viewport.element().into_any_element(),
                // First frame: nothing painted, the window is fully
                // transparent until the viewport element exists.
                None => gpui::div().size_full().into_any_element(),
            })
            .child(inspector_panel(&controls, self.controls.clone()))
    }
}

/// Small control card: speed, cube count, shape selector.
fn inspector_panel(controls: &Controls, shared: Arc<Mutex<Controls>>) -> impl IntoElement {
    let row = |label: &str, value: String| {
        gpui::div()
            .flex()
            .justify_between()
            .gap_2()
            .child(
                gpui::div()
                    .text_xs()
                    .text_color(gpui::rgb(DIM_FG))
                    .child(label.to_string()),
            )
            .child(
                gpui::div()
                    .text_xs()
                    .text_color(gpui::rgb(ROW_FG))
                    .child(value),
            )
    };
    let step_button = |label: &'static str, shared: Arc<Mutex<Controls>>, f: fn(&mut Controls)| {
        gpui::div()
            .id(label)
            .px_2()
            .py_0p5()
            .rounded_sm()
            .bg(gpui::rgb(0x45475a))
            .hover(|style| style.bg(gpui::rgb(0x585b70)))
            .cursor_pointer()
            .text_xs()
            .text_color(gpui::rgb(ROW_FG))
            .child(label)
            .on_click(move |_, _, _| {
                f(&mut shared.lock().unwrap());
            })
    };
    let shape_button =
        |label: &'static str, shape: Shape, active: bool, shared: Arc<Mutex<Controls>>| {
            gpui::div()
                .id(label)
                .px_2()
                .py_0p5()
                .rounded_sm()
                .bg(if active {
                    gpui::rgb(ACCENT)
                } else {
                    gpui::rgb(0x45475a)
                })
                .hover(|style| style.bg(gpui::rgb(0x585b70)))
                .cursor_pointer()
                .text_xs()
                .text_color(if active {
                    gpui::rgb(0x11111b)
                } else {
                    gpui::rgb(ROW_FG)
                })
                .child(label)
                .on_click(move |_, _, _| {
                    shared.lock().unwrap().shape = shape;
                })
        };

    gpui::div()
        .absolute()
        .bottom_2()
        .right_2()
        .w(px(180.0))
        .flex()
        .flex_col()
        .gap_1p5()
        .p_2()
        .rounded_md()
        .bg(gpui::rgb(PANEL_BG))
        .child(
            gpui::div()
                .text_xs()
                .text_color(gpui::rgb(ACCENT))
                .child("inspector"),
        )
        .child(row("speed", format!("×{:.2}", controls.speed)))
        .child(
            gpui::div()
                .flex()
                .gap_1()
                .child(step_button("−", shared.clone(), |c| {
                    c.speed = (c.speed / 1.25).clamp(0.05, 10.0)
                }))
                .child(step_button("+", shared.clone(), |c| {
                    c.speed = (c.speed * 1.25).clamp(0.05, 10.0)
                })),
        )
        .child(row(
            "cubes",
            format!("{} / {}", controls.actual_count, controls.target_count),
        ))
        .child(
            gpui::div()
                .flex()
                .gap_1()
                .child(step_button("−", shared.clone(), |c| {
                    c.target_count = c.target_count.saturating_sub(10).max(1)
                }))
                .child(step_button("+", shared.clone(), |c| {
                    c.target_count = (c.target_count + 10).min(500)
                })),
        )
        .child(row("shape", String::new()))
        .child(
            gpui::div()
                .flex()
                .gap_1()
                .child(shape_button(
                    "helix",
                    Shape::Helix,
                    controls.shape == Shape::Helix,
                    shared.clone(),
                ))
                .child(shape_button(
                    "tornado",
                    Shape::Tornado,
                    controls.shape == Shape::Tornado,
                    shared.clone(),
                )),
        )
}

// --- bevy scene ---

/// One cube in the effect.
#[derive(Component)]
struct Spiral {
    angle: f32,
    radius: f32,
    y: f32,
    rise: f32,
    spin: f32,
}

const TOP: f32 = 6.0;
const BOTTOM: f32 = -6.0;

#[derive(Resource)]
struct CubeAssets {
    mesh: Handle<Mesh>,
}

fn setup_scene(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    controls: Res<SharedControls>,
) {
    use bevy::core_pipeline::tonemapping::Tonemapping;

    // Fully transparent: the window is a hole wherever nothing renders.
    commands.insert_resource(ClearColor(Color::srgba(0.0, 0.0, 0.0, 0.0)));

    commands.spawn((
        Camera3d::default(),
        Camera::default(),
        Tonemapping::None,
        Transform::from_xyz(0.0, 0.0, 14.0).looking_at(Vec3::ZERO, Vec3::Y),
    ));
    commands.spawn((
        DirectionalLight {
            shadow_maps_enabled: false,
            ..default()
        },
        Transform::from_xyz(3.0, 6.0, 2.0).looking_at(Vec3::ZERO, Vec3::Y),
    ));

    let cube_assets = CubeAssets {
        mesh: meshes.add(Cuboid::from_length(0.45)),
    };

    let target = controls.0.lock().unwrap().target_count;
    commands.insert_resource(cube_assets);
    // Spawned by sync_count; nothing here.
    let _ = target;
}

/// Spawns/removes cubes until the live count matches the target.
fn sync_count(
    mut commands: Commands,
    controls: Res<SharedControls>,
    assets: Option<Res<CubeAssets>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    existing: Query<Entity, With<Spiral>>,
) {
    let Some(assets) = assets else { return };
    let mut controls = controls.0.lock().unwrap();
    controls.actual_count = existing.iter().count();

    let target = controls.target_count;
    let live = controls.actual_count;
    if live < target {
        let mut rng = 0xBADA55BADA55BADAu64;
        for _ in 0..(target - live).min(20) {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            let unit = (rng % 1000) as f32 / 1000.0;
            let (r, g, b) = (0.3 + unit * 0.7, 0.3 + unit * 0.7, 0.3 + unit * 0.7);
            commands.spawn((
                Mesh3d(assets.mesh.clone()),
                MeshMaterial3d(materials.add(StandardMaterial {
                    base_color: Color::srgb(r, g, b),
                    reflectance: 0.1,
                    ..default()
                })),
                Spiral {
                    angle: unit * std::f32::consts::TAU,
                    radius: 1.2 + unit * 2.0,
                    y: BOTTOM + unit * (TOP - BOTTOM),
                    rise: 0.4 + unit * 0.6,
                    spin: 0.8 + unit * 0.8,
                },
            ));
        }
    } else if live > target {
        for entity in existing.iter().skip(target) {
            commands.entity(entity).despawn();
        }
    }
}

/// Moves each cube according to the selected shape; at the top it
/// re-enters at the bottom at a random spot.
fn update_cubes(
    time: Res<Time>,
    controls: Res<SharedControls>,
    mut query: Query<(&mut Spiral, &mut Transform)>,
) {
    let (speed, shape) = {
        let controls = controls.0.lock().unwrap();
        (controls.speed, controls.shape)
    };
    let dt = time.delta_secs() * speed;

    // System-local RNG for re-entry spots.
    let mut rng = 0xA5A5A5A5A5A5A5A5u64 ^ time.elapsed_secs().to_bits() as u64;
    let mut next = move || {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        rng
    };

    for (mut spiral, mut transform) in &mut query {
        spiral.angle += spiral.spin * dt;
        spiral.y += spiral.rise * dt;
        if spiral.y > TOP {
            spiral.y = BOTTOM;
            spiral.angle = (next() % 1000) as f32 / 1000.0 * std::f32::consts::TAU;
            spiral.radius = 1.2 + (next() % 1000) as f32 / 1000.0 * 2.0;
        }

        let radius = match shape {
            Shape::Helix => spiral.radius,
            // Tornado: funnel — wide and sparse at the top.
            Shape::Tornado => {
                let t = (spiral.y - BOTTOM) / (TOP - BOTTOM);
                0.8 + t * 4.0
            }
        };
        transform.translation = Vec3::new(
            spiral.angle.cos() * radius,
            spiral.y,
            spiral.angle.sin() * radius,
        );
        // Tumble along the helix tangent.
        transform.rotation =
            Quat::from_rotation_y(-spiral.angle) * Quat::from_rotation_x(spiral.angle * 0.5);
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
