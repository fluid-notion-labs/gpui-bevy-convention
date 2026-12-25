//! Spike: ~50 instanced spheres on 3D positions, bevy 3D only, shown in a
//! gpui window through the zero-copy viewport (shared wgpu device).
//!
//! All 2D (window, overlay label) is gpui. Bevy only renders the scene.
//! Drag to orbit, scroll to zoom.
//!
//! Run with `cargo run --example graph3d`.

use std::sync::{Arc, Mutex};

use bevy::prelude::*;
use gpui::{
    prelude::*, px, size, App, Application, Bounds, Context, IntoElement, ParentElement, Render,
    Styled, Window, WindowBounds, WindowOptions,
};
use gpui_bevy::{InputEvent, Viewport, ViewportOptions};
use gpui_wgpu::{GpuContext, GpuContextConfig};

const NODE_COUNT: usize = 50;

#[derive(Clone, Copy)]
struct Orbit {
    yaw: f32,
    pitch: f32,
    distance: f32,
}

#[derive(Resource, Clone)]
struct SharedOrbit(Arc<Mutex<Orbit>>);

#[derive(Component)]
struct Orbiter;

fn main() {
    let _ = env_logger::try_init();

    let config = GpuContextConfig::default().with_all_adapter_features(true);
    let gpu_context = GpuContext::new(config);
    let platform = gpui_linux::current_platform_with_gpu(gpu_context.clone());
    let orbit = Arc::new(Mutex::new(Orbit { yaw: 0.6, pitch: 0.4, distance: 14.0 }));

    Application::with_platform(platform).run(move |cx: &mut App| {
        let bounds = Bounds { origin: Default::default(), size: size(px(900.0), px(650.0)) };
        let window = cx
            .open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                |_, cx| cx.new(|_| GraphView { viewport: None }),
            )
            .expect("failed to open window");

        let viewport = Viewport::new(&gpu_context, ViewportOptions {}, {
            let orbit = orbit.clone();
            move |app| {
                app.insert_resource(SharedOrbit(orbit));
                app.add_systems(Startup, setup_scene);
                app.add_systems(Update, orbit_camera);
            }
        })
        .expect("failed to build viewport");

        viewport.on_input({
            let orbit = orbit.clone();
            move |event| {
                let mut orbit = orbit.lock().unwrap();
                match event {
                    InputEvent::Drag { dx, dy } => {
                        orbit.yaw -= dx * 0.01;
                        orbit.pitch = (orbit.pitch + dy * 0.01).clamp(-1.45, 1.45);
                    }
                    InputEvent::Scroll { dy } => {
                        orbit.distance = (orbit.distance * (-dy / 300.0).exp()).clamp(3.0, 40.0);
                    }
                    InputEvent::DragStart | InputEvent::DragEnd => {}
                }
            }
        });

        window
            .update(cx, |view: &mut GraphView, _, _| view.viewport = Some(viewport))
            .unwrap();
        cx.activate(true);
    });
}

struct GraphView {
    viewport: Option<Viewport>,
}

impl Render for GraphView {
    fn render(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        window.request_animation_frame();
        gpui::div()
            .size_full()
            .bg(gpui::rgb(0x11111b))
            .child(match &self.viewport {
                Some(viewport) => viewport.element().into_any_element(),
                None => gpui::div().size_full().into_any_element(),
            })
            .child(
                gpui::div()
                    .absolute()
                    .top_2()
                    .left_2()
                    .text_xs()
                    .text_color(gpui::rgb(0xa6adc8))
                    .child(format!("graph3d: {NODE_COUNT} nodes, drag orbit, scroll zoom")),
            )
    }
}

/// Deterministic layout: points on a Fibonacci spiral over a sphere, with a
/// per-index radius wobble so it is not a plain shell.
fn node_position(i: usize) -> Vec3 {
    let n = NODE_COUNT as f32;
    let t = (i as f32 + 0.5) / n;
    let polar = (1.0 - 2.0 * t).acos();
    let azimuth = std::f32::consts::PI * (1.0 + 5.0_f32.sqrt()) * i as f32;
    let radius = 4.0 + 1.5 * ((i * 37 % 11) as f32 / 10.0);
    radius * Vec3::new(polar.sin() * azimuth.cos(), polar.cos(), polar.sin() * azimuth.sin())
}

fn setup_scene(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
) {
    commands.insert_resource(ClearColor(Color::srgb(0.07, 0.07, 0.11)));
    commands.spawn((Camera3d::default(), Orbiter, Transform::from_xyz(0.0, 0.0, 14.0)));
    commands.spawn((
        DirectionalLight { shadow_maps_enabled: false, ..default() },
        Transform::from_xyz(3.0, 6.0, 4.0).looking_at(Vec3::ZERO, Vec3::Y),
    ));
    commands.insert_resource(GlobalAmbientLight { brightness: 300.0, ..default() });

    // One mesh + one material: bevy batches these into instanced draws.
    let mesh = meshes.add(Sphere::new(0.3).mesh().uv(24, 16));
    let material = materials.add(StandardMaterial {
        base_color: Color::srgb(0.54, 0.71, 0.98),
        perceptual_roughness: 0.5,
        ..default()
    });
    for i in 0..NODE_COUNT {
        commands.spawn((
            Mesh3d(mesh.clone()),
            MeshMaterial3d(material.clone()),
            Transform::from_translation(node_position(i)),
        ));
    }
}

fn orbit_camera(orbit: Res<SharedOrbit>, mut cameras: Query<&mut Transform, With<Orbiter>>) {
    let orbit = *orbit.0.lock().unwrap();
    for mut transform in &mut cameras {
        let rotation = Quat::from_euler(EulerRot::YXZ, orbit.yaw, -orbit.pitch, 0.0);
        *transform = Transform::from_translation(rotation * Vec3::new(0.0, 0.0, orbit.distance))
            .looking_at(Vec3::ZERO, Vec3::Y);
    }
}
