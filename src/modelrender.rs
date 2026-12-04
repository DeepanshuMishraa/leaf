//! Assimp meshes rendered into RGBA frames for Linux Kitty graphics terminals.
//! Orthographic projection keeps fitting and panning independent of model units.

use std::path::Path;

use asset_importer::material::{Material, TextureType};
use asset_importer::postprocess::PostProcessSteps;
use asset_importer::texture::TextureDataRef;
use glam::{Quat, Vec2, Vec3};
use image::{Rgba, RgbaImage};

use crate::modelview::Request;

struct Surface {
    color: Vec3,
    texture: Option<RgbaImage>,
    uv_channel: usize,
}

impl Surface {
    fn load(scene: &asset_importer::Scene, material: &Material, source: &Path, gltf: bool) -> Self {
        let color = material
            .base_color()
            .map(|c| Vec3::new(c.x, c.y, c.z))
            .or_else(|| material.diffuse_color().map(|c| Vec3::new(c.x, c.y, c.z)))
            .unwrap_or(Vec3::splat(0.8));
        let map = material
            .base_color_texture(0)
            .or_else(|| material.texture(TextureType::Diffuse, 0));
        let texture = map.as_ref().and_then(|map| {
            if let Some(texture) = scene.embedded_texture_by_name(&map.path).ok().flatten() {
                return match texture.data_ref().ok()? {
                    TextureDataRef::Compressed(bytes) => image::load_from_memory(bytes)
                        .ok()
                        .map(|image| image.into_rgba8()),
                    TextureDataRef::Texels(pixels) => RgbaImage::from_raw(
                        texture.width(),
                        texture.height(),
                        pixels
                            .iter()
                            .flat_map(|pixel| [pixel.r, pixel.g, pixel.b, pixel.a])
                            .collect(),
                    ),
                };
            }
            let base = source.parent()?;
            let path = if gltf {
                url::Url::from_directory_path(base)
                    .ok()?
                    .join(&map.path)
                    .ok()?
                    .to_file_path()
                    .ok()?
            } else {
                // Models exported on Windows often name textures with `\`.
                base.join(map.path.replace('\\', "/"))
            };
            image::open(path).ok().map(|image| image.into_rgba8())
        });
        Self {
            color,
            texture: texture.filter(|image| image.width() > 0 && image.height() > 0),
            uv_channel: map.map_or(0, |map| map.uv_index as usize),
        }
    }

    fn sample(&self, uv: Vec2, shade: f32) -> Option<Rgba<u8>> {
        let mut color = self.color;
        if let Some(texture) = &self.texture {
            let (width, height) = texture.dimensions();
            let x = ((uv.x.rem_euclid(1.) * width as f32) as u32).min(width - 1);
            let y = ((uv.y.rem_euclid(1.) * height as f32) as u32).min(height - 1);
            let [r, g, b, a] = texture.get_pixel(x, y).0;
            if a < 128 {
                return None;
            }
            color *= Vec3::new(r.into(), g.into(), b.into()) / 255.;
        }
        let rgb = (color * shade).clamp(Vec3::ZERO, Vec3::ONE) * 255.;
        Some(Rgba([rgb.x as u8, rgb.y as u8, rgb.z as u8, 255]))
    }
}

struct Mesh {
    positions: Vec<Vec3>,
    normals: Vec<Vec3>,
    uv: Vec<Vec2>,
    triangles: Vec<[u32; 3]>,
    material: usize,
}

struct Model {
    meshes: Vec<Mesh>,
    materials: Vec<Surface>,
}

impl Model {
    fn load(path: &Path) -> Result<Self, String> {
        let scene = crate::model::import(
            path,
            PostProcessSteps::PRE_TRANSFORM_VERTICES | PostProcessSteps::FLIP_UVS,
        )?;
        let gltf = crate::model::is_gltf(&scene);
        let mut materials: Vec<_> = scene
            .materials()
            .map(|material| Surface::load(&scene, &material, path, gltf))
            .collect();
        let fallback = materials.len();
        materials.push(Surface {
            color: Vec3::splat(0.8),
            texture: None,
            uv_channel: 0,
        });

        let mut low = Vec3::splat(f32::INFINITY);
        let mut high = Vec3::splat(f32::NEG_INFINITY);
        let mut meshes = Vec::new();
        for mesh in scene.meshes() {
            let positions: Vec<_> = mesh
                .vertices_iter()
                .map(|p| Vec3::new(p.x, p.y, p.z))
                .collect();
            let triangles: Vec<_> = mesh
                .faces()
                .filter_map(|face| {
                    let indices: [u32; 3] = face.indices().try_into().ok()?;
                    indices
                        .iter()
                        .all(|&index| positions.get(index as usize).is_some_and(|p| p.is_finite()))
                        .then_some(indices)
                })
                .collect();
            if triangles.is_empty() {
                continue;
            }
            for &i in triangles.iter().flatten() {
                let p = positions[i as usize];
                low = low.min(p);
                high = high.max(p);
            }
            let material = mesh.material_index().min(fallback);
            let uv_slot = materials[material].uv_channel;
            meshes.push(Mesh {
                positions,
                normals: mesh
                    .normals_iter()
                    .map(|n| Vec3::new(n.x, n.y, n.z))
                    .collect(),
                uv: mesh
                    .texture_coords_iter2(uv_slot)
                    .map(|t| Vec2::new(t.x, t.y))
                    .collect(),
                triangles,
                material,
            });
        }
        let center = low * 0.5 + high * 0.5;
        let extent = high * 0.5 - low * 0.5;
        let scale = extent.max_element();
        if !scale.is_finite() || scale <= 0. {
            return Err("The file has no renderable triangle geometry.".into());
        }
        let radius = (extent / scale).length();
        for position in meshes.iter_mut().flat_map(|mesh| &mut mesh.positions) {
            *position = (*position - center) / scale / radius;
        }
        Ok(Self { meshes, materials })
    }

    fn render(&self, camera: &Camera, request: &Request, light: bool) -> RgbaImage {
        let mut frame = Frame::new(request.width, request.height, light);
        let rotation = camera.rotation().conjugate();
        let scale = camera.pixel_scale(request);
        let center = Vec2::new(request.width as f32, request.height as f32) * 0.5;
        let key = Vec3::new(-0.45, 0.65, 1.).normalize();
        for mesh in &self.meshes {
            let points: Vec<_> = mesh
                .positions
                .iter()
                .map(|&position| {
                    let p = rotation * (position - camera.target);
                    Vec3::new(center.x + p.x * scale, center.y - p.y * scale, -p.z)
                })
                .collect();
            let surface = &self.materials[mesh.material];
            for indices in &mesh.triangles {
                let indices = indices.map(|i| i as usize);
                let triangle = indices.map(|i| points[i]);
                let normal = (mesh.positions[indices[1]] - mesh.positions[indices[0]])
                    .cross(mesh.positions[indices[2]] - mesh.positions[indices[0]])
                    .normalize_or_zero();
                let shade = indices.map(|i| {
                    let normal = mesh.normals.get(i).copied().unwrap_or(normal);
                    0.38 + 0.62 * (rotation * normal).dot(key).abs().min(1.)
                });
                let uv = indices.map(|i| mesh.uv.get(i).copied().unwrap_or_default());
                frame.triangle(triangle, uv, shade, surface, request.wireframe);
            }
        }
        frame.pixels
    }
}

struct Camera {
    yaw: f32,
    pitch: f32,
    zoom: f32,
    target: Vec3,
}

impl Default for Camera {
    fn default() -> Self {
        Self {
            yaw: 0.45,
            pitch: 0.26,
            zoom: 1.,
            target: Vec3::ZERO,
        }
    }
}

impl Camera {
    fn rotation(&self) -> Quat {
        Quat::from_rotation_y(self.yaw) * Quat::from_rotation_x(-self.pitch)
    }

    fn pixel_scale(&self, request: &Request) -> f32 {
        request.width.min(request.height) as f32 * 0.44 / self.zoom
    }

    fn update(&mut self, request: &Request) {
        if request.fit {
            *self = Self::default();
        }
        self.yaw = (self.yaw + request.orbit[0]).rem_euclid(std::f32::consts::TAU);
        self.pitch = (self.pitch + request.orbit[1]).clamp(-1.55, 1.55);
        let world_per_viewport = request.height as f32 / self.pixel_scale(request);
        let [x, y] = request.pan;
        self.target += self.rotation() * Vec3::new(-x, y, 0.) * world_per_viewport;
        self.zoom = (self.zoom * request.zoom).clamp(0.18, 25.);
    }
}

struct Frame {
    pixels: RgbaImage,
    depth: Vec<f32>,
}

impl Frame {
    fn new(width: u32, height: u32, light: bool) -> Self {
        let value = if light { 242 } else { 28 };
        Self {
            pixels: RgbaImage::from_pixel(width, height, Rgba([value, value, value, 255])),
            depth: vec![f32::INFINITY; (width * height) as usize],
        }
    }

    fn triangle(
        &mut self,
        points: [Vec3; 3],
        uv: [Vec2; 3],
        shade: [f32; 3],
        surface: &Surface,
        wireframe: bool,
    ) {
        let [a, b, c] = points.map(|v| v.truncate());
        let area = (b - a).perp_dot(c - a);
        if area.abs() < f32::EPSILON || !area.is_finite() {
            return;
        }
        let (width, height) = self.pixels.dimensions();
        let min = a.min(b).min(c).floor().max(Vec2::ZERO);
        let max = a
            .max(b)
            .max(c)
            .ceil()
            .min(Vec2::new(width as f32, height as f32));
        let reciprocal = area.recip();
        let edge_width = if wireframe {
            Vec3::new((c - b).length(), (a - c).length(), (b - a).length()) / area.abs()
        } else {
            Vec3::ZERO
        };
        let depths = Vec3::new(points[0].z, points[1].z, points[2].z);
        let shades = Vec3::from_array(shade);
        for y in min.y as u32..max.y as u32 {
            for x in min.x as u32..max.x as u32 {
                let p = Vec2::new(x as f32 + 0.5, y as f32 + 0.5);
                let first = (c - b).perp_dot(p - b) * reciprocal;
                let second = (a - c).perp_dot(p - c) * reciprocal;
                let weights = Vec3::new(first, second, 1. - first - second);
                if weights.min_element() < 0. || wireframe && weights.cmpgt(edge_width).all() {
                    continue;
                }
                let z = weights.dot(depths);
                let index = (y * width + x) as usize;
                if z >= self.depth[index] {
                    continue;
                }
                let texel = uv[0] * weights.x + uv[1] * weights.y + uv[2] * weights.z;
                if let Some(color) = surface.sample(texel, weights.dot(shades)) {
                    self.pixels.put_pixel(x, y, color);
                    self.depth[index] = z;
                }
            }
        }
    }
}

#[cfg(target_os = "linux")]
pub fn run(path: &Path) -> std::process::ExitCode {
    use std::io::{self, BufRead, Write};
    use std::process::ExitCode;

    let model = match Model::load(path) {
        Ok(model) => model,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::from(65);
        }
    };
    let light = std::env::var_os("LEAF_MODEL_LIGHT").is_some_and(|value| value == "1");
    let result = (|| -> io::Result<()> {
        let mut output = io::stdout().lock();
        output.write_all(&[1])?;
        output.flush()?;
        let mut camera = Camera::default();
        for line in io::stdin().lock().lines() {
            let request: Request = serde_json::from_str(&line?)?;
            if !(1..=1280).contains(&request.width) || !(1..=1280).contains(&request.height) {
                return Err(io::ErrorKind::InvalidData.into());
            }
            camera.update(&request);
            output.write_all(model.render(&camera, &request, light).as_raw())?;
            output.flush()?;
        }
        Ok(())
    })();
    if result.is_ok() {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(74)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_can_be_fitted_rotated_and_drawn_as_wireframe() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("model.obj");
        std::fs::write(&path, "v -1 -1 0\nv 1 -1 0\nv 0 1 0\nf 1 2 3\n").unwrap();
        let model = Model::load(&path).unwrap();
        let mut camera = Camera::default();
        let mut request = Request {
            width: 96,
            height: 72,
            orbit: [0.; 2],
            pan: [0.; 2],
            zoom: 1.,
            fit: true,
            wireframe: false,
        };
        camera.update(&request);
        let filled = model.render(&camera, &request, false);
        let background = filled.get_pixel(0, 0);
        let count = |image: &RgbaImage| image.pixels().filter(|p| *p != background).count();
        assert!(count(&filled) > 400);
        request.wireframe = true;
        let wire = model.render(&camera, &request, false);
        assert!((1..count(&filled)).contains(&count(&wire)));
        request.wireframe = false;
        request.orbit = [0.8, 0.1];
        camera.update(&request);
        assert_ne!(model.render(&camera, &request, false), filled);
    }
}
