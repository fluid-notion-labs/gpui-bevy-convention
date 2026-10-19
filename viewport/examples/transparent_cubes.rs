//! A transparent window with a helix of cubes spiraling up over the
//! desktop.
//!
//! The whole surface carries alpha: the scene renders with a transparent
//! clear color, and whatever the camera doesn't see through the viewport
//! texture becomes a hole in the window — the compositor shows the
//! desktop behind it.
//!
//! Drag to orbit, scroll to zoom the camera, `w` speeds the spiral up,
//! `s` slows it down. When a cube reaches the top of the column it
//! re-enters at the bottom at a random spot.
//!
//! Run with `cargo run -p bevy-viewport --example transparent_cubes`.

use std::sync::{Arc, Mutex};

use bevy::prelude::*;
use gpui::{
    prelude::*,
    px, App, Application, Bounds, Context, FocusHandle, IntoElement, ParentElement, Pixels,
    Render, Styled, Window, WindowBounds, WindowOptions, size,
};
use gpui_wgpu::{GpuContext, GpuContextConfig};

use bevy_viewport::{r600_compat, InputEvent, Viewport, ViewportOptions};

fn main() {
    let _ = env_logger::try_init();

    let config = GpuContextConfig::default().with_all_adapter_features(true);
    let config = match r600_compat() {
        true => config.with_constrained_limits(gpui_wgpu::wgpu::Limits {
            max_storage_buffers_per_shader_stage: 0,
            ..Default::default()
        }),
        false => config,
    };
    let gpu_context = GpuContext::new(config);
    let platform = gpui_linux::current_platform_with_gpu(gpu_context.clone());

    let orbit = Arc::new(Mutex::new(OrbitState {
        distance: 16.0,
        ..Default::default()
    }));
    let speed: Arc<Mutex<f32>> = Arc::new(Mutex::new(1.0));

    Application::with_platform(platform).run(move |cx: &mut App| {
        let bounds = Bounds {
            origin: Default::default(),
            size: size(px(900.0), px(650.0)),
        };
        let window = cx
            .open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                |_, cx| {
                    cx.new(|cx| OverlayView {
                        viewport: None,
                        focus_handle: cx.focus_handle(),
                        speed: speed.clone(),
                    })
                },
            )
            .expect("failed to open window");

        let viewport = Viewport::new(
            &gpu_context,
            ViewportOptions {
                r600_compat: r600_compat(),
            },
            |app| {
                app.insert_resource(SharedOrbit(orbit.clone()));
                app.insert_resource(SharedSpeed(speed.clone()));
                app.add_systems(Startup, setup_scene);
                app.add_systems(Update, (orbit_camera, spiral));
            },
        )
        .expect("failed to build viewport");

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

        window
            .update(cx, |view: &mut OverlayView, window, cx| {
                view.viewport = Some(viewport);
                // Keyboard goes to the overlay div.
                view.focus_handle.focus(window, cx);
            })
            .unwrap();

        cx.activate(true);
    });
}

struct OverlayView {
    viewport: Option<Viewport>,
    focus_handle: FocusHandle,
    speed: Arc<Mutex<f32>>,
}

impl Render for OverlayView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Keep frames coming so the scene animates.
        window.request_animation_frame();

        let speed_label = format!("speed ×{:.2}", *self.speed.lock().unwrap());

        gpui::div()
            .id("overlay")
            .size_full()
            .track_focus(&self.focus_handle)
            .on_key_down({
                let speed = self.speed.clone();
                move |event: &gpui::KeyDownEvent, _, _| {
                    let factor = match event.keystroke.key.as_str() {
                        "w" | "W" => 1.15,
                        "s" | "S" => 1.0 / 1.15,
                        _ => return,
                    };
                    let mut speed = speed.lock().unwrap();
                    *speed = (*speed * factor).clamp(0.05, 10.0);
                }
            })
            .child(match &self.viewport {
                Some(viewport) => viewport.element().into_any_element(),
                // First frame: nothing painted, the window is fully
                // transparent until the viewport element exists.
                None => gpui::div().size_full().into_any_element(),
            })
            .child(
                // A small floating readout; the desktop shows around it.
                gpui::div()
                    .absolute()
                    .bottom_2()
                    .left_2()
                    .px_2()
                    .py_1()
                    .rounded_sm()
                    .bg(gpui::rgb(0x313244))
                    .text_xs()
                    .text_color(gpui::rgb(0xcdd6f4))
                    .child(speed_label),
            )
    }
}

// --- scene ---

#[derive(Clone, Copy, Default)]
struct OrbitState {
    yaw: f32,
    pitch: f32,
    distance: f32,
}

#[derive(Resource, Clone)]
struct SharedOrbit(Arc<Mutex<OrbitState>>);

/// Spiral speed multiplier, driven by the gpui key handler.
#[derive(Resource, Clone)]
struct SharedSpeed(Arc<Mutex<f32>>);

/// One cube on the rising helix.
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

fn setup_scene(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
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

    // Deterministic RNG for the initial scatter.
    let mut rng = 0x2545F4914F6CDD1Du64;
    let unit = |rng: &mut u64| {
        *rng ^= *rng << 13;
        *rng ^= *rng >> 7;
        *rng ^= *rng << 17;
        (*rng % 1000) as f32 / 1000.0
    };

    let mesh = meshes.add(Cuboid::from_length(0.45));
    for _ in 0..100 {
        // Randomly placed along the column, then spiraling.
        let (r, g, b) = (unit(&mut rng), unit(&mut rng), unit(&mut rng));
        commands.spawn((
            Mesh3d(mesh.clone()),
            MeshMaterial3d(materials.add(StandardMaterial {
                base_color: Color::srgb(r, g, b),
                reflectance: 0.1,
                ..default()
            })),
            Spiral {
                angle: unit(&mut rng) * std::f32::consts::TAU,
                radius: 1.2 + unit(&mut rng) * 2.0,
                y: BOTTOM + unit(&mut rng) * (TOP - BOTTOM),
                rise: 0.4 + unit(&mut rng) * 0.6,
                spin: 0.8 + unit(&mut rng) * 0.8,
            },
        ));
    }
}

/// Moves each cube along the helix; at the top it re-enters at the
/// bottom at a random spot.
fn spiral(
    time: Res<Time>,
    speed: Res<SharedSpeed>,
    mut query: Query<(&mut Spiral, &mut Transform)>,
) {
    let speed = *speed.0.lock().unwrap();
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
        transform.translation = Vec3::new(
            spiral.angle.cos() * spiral.radius,
            spiral.y,
            spiral.angle.sin() * spiral.radius,
        );
        // Tumble along the helix tangent.
        transform.rotation = Quat::from_rotation_y(-spiral.angle)
            * Quat::from_rotation_x(spiral.angle * 0.5);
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
