//! A transparent window with a cube grid floating over the desktop.
//!
//! The whole surface carries alpha: the scene renders with a transparent
//! clear color, and whatever the camera doesn't see through the viewport
//! texture becomes a hole in the window — the compositor shows the
//! desktop behind it. Drag to orbit, scroll to zoom the camera.
//!
//! Run with `cargo run -p bevy-viewport --example transparent_cubes`.

use std::sync::{Arc, Mutex};

use bevy::prelude::*;
use gpui::{
    prelude::*,
    px, App, Application, Bounds, Context, IntoElement, ParentElement, Pixels, Render, Styled,
    Window, WindowBounds, WindowOptions, size,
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

    let orbit: Arc<Mutex<OrbitState>> = Arc::default();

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
                |_, cx| cx.new(|_| OverlayView { viewport: None }),
            )
            .expect("failed to open window");

        let viewport = Viewport::new(
            &gpu_context,
            ViewportOptions {
                r600_compat: r600_compat(),
            },
            |app| {
                app.insert_resource(SharedOrbit(orbit.clone()));
                app.add_systems(Startup, setup_scene);
                app.add_systems(Update, orbit_camera);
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
            .update(cx, |view: &mut OverlayView, _, _| {
                view.viewport = Some(viewport);
            })
            .unwrap();

        cx.activate(true);
    });
}

struct OverlayView {
    viewport: Option<Viewport>,
}

impl Render for OverlayView {
    fn render(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        // Keep frames coming so the scene animates.
        window.request_animation_frame();
        match &self.viewport {
            Some(viewport) => viewport.element().into_any_element(),
            // First frame: nothing painted, the window is fully
            // transparent until the viewport element exists.
            None => gpui::div().into_any_element(),
        }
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

fn setup_scene(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    orbit: ResMut<SharedOrbit>,
) {
    use bevy::core_pipeline::tonemapping::Tonemapping;

    // Fully transparent: the window is a hole wherever nothing renders.
    commands.insert_resource(ClearColor(Color::srgba(0.0, 0.0, 0.0, 0.0)));

    let mut orbit = orbit.0.lock().unwrap();
    orbit.distance = 8.0;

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

    // A 6×6×6 grid of colored cubes, deterministic per-run.
    let mut rng = 0x2545F4914F6CDD1Du64;
    let mut next = move || {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        rng
    };

    let mesh = meshes.add(Cuboid::from_length(1.0));
    let spacing = 1.4;
    let half = 2.5 * spacing;
    for x in 0..6 {
        for y in 0..6 {
            for z in 0..6 {
                let (r, g, b) = (
                    0.3 + (next() % 1000) as f32 / 1000.0 * 0.7,
                    0.3 + (next() % 1000) as f32 / 1000.0 * 0.7,
                    0.3 + (next() % 1000) as f32 / 1000.0 * 0.7,
                );
                let scale = 0.25 + (next() % 1000) as f32 / 1000.0 * 0.35;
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
