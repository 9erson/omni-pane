//! SceneKit (Metal) frames rendered offscreen with the software renderer's
//! camera, so probing, annotations and snapshots line up in both. The frame
//! is displayed as an ordinary GPUI image: no `NSView` can cover an overlay,
//! nothing renders while the camera is still, and every SceneKit object is
//! released before this returns.
use super::{Camera, Pin, SceneMesh};

#[cfg(not(target_os = "macos"))]
pub fn render_scenekit(
    _: &[SceneMesh<'_>],
    _: &[Pin],
    _: Camera,
    _: bool,
    _: bool,
    _: usize,
) -> Result<Vec<u8>, &'static str> {
    Err("SceneKit requires macOS.")
}

#[cfg(target_os = "macos")]
pub use macos::render_scenekit;

#[cfg(target_os = "macos")]
mod macos {
    use super::*;
    use crate::model3d::viewport::{cross, normalized, scene_bounds, sub};
    use objc2::encode::{Encode, Encoding, RefEncode};
    use objc2::rc::{Retained, autoreleasepool};
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    use objc2_core_foundation::{CGPoint, CGRect, CGSize};
    use objc2_core_graphics::{
        CGBitmapContextCreate, CGColorSpace, CGContext, CGImage, CGImageAlphaInfo,
    };
    use objc2_foundation::{NSArray, NSData, NSString};

    #[link(name = "SceneKit", kind = "framework")]
    unsafe extern "C" {
        static SCNGeometrySourceSemanticVertex: &'static NSString;
        static SCNGeometrySourceSemanticNormal: &'static NSString;
        static SCNLightingModelLambert: &'static NSString;
        static SCNLightingModelConstant: &'static NSString;
        static SCNLightTypeAmbient: &'static NSString;
        static SCNLightTypeDirectional: &'static NSString;
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Vector3([f64; 3]);
    // SAFETY: matches `SCNVector3`, three `CGFloat`s on macOS.
    unsafe impl Encode for Vector3 {
        const ENCODING: Encoding = Encoding::Struct("SCNVector3", &[const { Encoding::Double }; 3]);
    }
    unsafe impl RefEncode for Vector3 {
        const ENCODING_REF: Encoding = Encoding::Pointer(&Self::ENCODING);
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Matrix4([f64; 16]);
    // SAFETY: matches `SCNMatrix4`, a `CATransform3D` on macOS.
    unsafe impl Encode for Matrix4 {
        const ENCODING: Encoding =
            Encoding::Struct("CATransform3D", &[const { Encoding::Double }; 16]);
    }

    type Object = Retained<AnyObject>;

    /// Row-vector projection reproducing [`Camera::screen`], with Metal's
    /// 0..1 clip depth.
    fn projection(camera: Camera) -> Matrix4 {
        let (near, far) = (0.05, 100.);
        let [ox, oy] = camera.offset.map(|v| f64::from(v) * 2.);
        let k = f64::from(camera.scale) * 0.9;
        let mut m = [0.; 16];
        if camera.perspective {
            (m[0], m[5]) = (k * 3., k * 3.);
            (m[8], m[9]) = (-ox, oy);
            m[10] = -far / (far - near);
            m[11] = -1.;
            m[14] = -far * near / (far - near);
        } else {
            (m[0], m[5]) = (k, k);
            (m[12], m[13]) = (ox, -oy);
            m[10] = -1. / (far - near);
            m[14] = -near / (far - near);
            m[15] = 1.;
        }
        Matrix4(m)
    }

    fn color([r, g, b, a]: [u8; 4]) -> Object {
        let [r, g, b, a] = [r, g, b, a].map(|v| f64::from(v) / 255.);
        // SAFETY: documented NSColor constructor.
        unsafe { msg_send![class!(NSColor), colorWithSRGBRed: r, green: g, blue: b, alpha: a] }
    }

    fn material(rgba: [u8; 4], model: &NSString, double_sided: bool, wire: bool) -> Object {
        // SAFETY: documented SCNMaterial accessors.
        unsafe {
            let material: Object = msg_send![class!(SCNMaterial), material];
            let _: () = msg_send![&*material, setLightingModelName: model];
            let diffuse: Object = msg_send![&*material, diffuse];
            let _: () = msg_send![&*diffuse, setContents: &*color(rgba)];
            let _: () = msg_send![&*material, setDoubleSided: double_sided];
            let _: () = msg_send![&*material, setFillMode: usize::from(wire)];
            material
        }
    }

    fn node(geometry: Option<&AnyObject>) -> Object {
        // SAFETY: documented SCNNode constructor; nil geometry is allowed.
        unsafe { msg_send![class!(SCNNode), nodeWithGeometry: geometry] }
    }

    fn bytes(values: &[f32]) -> Retained<NSData> {
        // SAFETY: any `f32` slice is valid to read as its bytes.
        NSData::with_bytes(unsafe {
            std::slice::from_raw_parts(values.as_ptr().cast(), size_of_val(values))
        })
    }

    fn source(values: &[f32], semantic: &NSString) -> Object {
        // SAFETY: the data holds `values.len() / 3` packed float triples.
        unsafe {
            msg_send![
                class!(SCNGeometrySource),
                geometrySourceWithData: &*bytes(values),
                semantic: semantic,
                vectorCount: (values.len() / 3) as isize,
                floatComponents: true,
                componentsPerVector: 3isize,
                bytesPerComponent: 4isize,
                dataOffset: 0isize,
                dataStride: 12isize
            ]
        }
    }

    /// One unindexed, flat-shaded geometry, already in view space.
    fn geometry(vertices: &[f32], normals: &[f32], material: &AnyObject) -> Object {
        let count = vertices.len() / 3;
        let indices: Vec<u32> = (0..count as u32).collect();
        // SAFETY: any `u32` slice is valid to read as its bytes.
        let indices = unsafe {
            std::slice::from_raw_parts(indices.as_ptr().cast(), count * size_of::<u32>())
        };
        // SAFETY: the element indexes exactly the vertices in the sources.
        unsafe {
            let element: Object = msg_send![
                class!(SCNGeometryElement),
                geometryElementWithData: &*NSData::with_bytes(indices),
                primitiveType: 0isize,
                primitiveCount: (count / 3) as isize,
                bytesPerIndex: 4isize
            ];
            let sources = NSArray::from_retained_slice(&[
                source(vertices, SCNGeometrySourceSemanticVertex),
                source(normals, SCNGeometrySourceSemanticNormal),
            ]);
            let elements = NSArray::from_retained_slice(&[element]);
            let geometry: Object = msg_send![
                class!(SCNGeometry),
                geometryWithSources: &*sources,
                elements: &*elements
            ];
            let materials = NSArray::from_slice(&[material]);
            let _: () = msg_send![&*geometry, setMaterials: &*materials];
            geometry
        }
    }

    fn light(kind: &NSString, intensity: f64) -> Object {
        let node = node(None);
        // SAFETY: documented SCNLight accessors.
        unsafe {
            let light: Object = msg_send![class!(SCNLight), light];
            let _: () = msg_send![&*light, setType: kind];
            let _: () = msg_send![&*light, setIntensity: intensity];
            let _: () = msg_send![&*node, setLight: &*light];
        }
        node
    }

    pub fn render_scenekit(
        meshes: &[SceneMesh<'_>],
        pins: &[Pin],
        camera: Camera,
        double_sided: bool,
        wire: bool,
        size: usize,
    ) -> Result<Vec<u8>, &'static str> {
        if !(1..=1024).contains(&size) {
            return Err("Unsupported viewport size.");
        }
        let (center, radius) = scene_bounds(meshes)?;
        autoreleasepool(|_| {
            // SAFETY: documented SceneKit selectors with matching signatures;
            // the renderer and its scene are used on this thread only.
            unsafe {
                let scene: Object = msg_send![class!(SCNScene), scene];
                let root: Object = msg_send![&*scene, rootNode];
                let add = |child: &AnyObject| {
                    let _: () = msg_send![&*root, addChildNode: child];
                };
                let to_view = camera.to_view(center, radius);
                for item in meshes {
                    let count = item.mesh.triangles.len() * 9;
                    let mut vertices = Vec::with_capacity(count);
                    let mut normals = Vec::with_capacity(count);
                    for triangle in &item.mesh.triangles {
                        let view = triangle.map(|p| to_view(p));
                        let normal =
                            normalized(cross(sub(view[1], view[0]), sub(view[2], view[0])));
                        for point in view {
                            vertices.extend(point);
                            normals.extend(normal);
                        }
                    }
                    let tint = item.tint.unwrap_or([155, 200, 248, 255]);
                    let material = material(tint, SCNLightingModelLambert, double_sided, wire);
                    add(&node(Some(&geometry(&vertices, &normals, &material))));
                }
                for pin in pins {
                    let view = to_view(pin.point);
                    let depth = if camera.perspective {
                        (3. - view[2]).max(0.05) / 3.
                    } else {
                        1.
                    };
                    let r = f64::from(3.5 * depth / (0.45 * camera.scale * size as f32));
                    let sphere: Object = msg_send![class!(SCNSphere), sphereWithRadius: r];
                    let material = material(pin.color, SCNLightingModelConstant, false, false);
                    let materials = NSArray::from_slice(&[&*material]);
                    let _: () = msg_send![&*sphere, setMaterials: &*materials];
                    let pin = node(Some(&sphere));
                    let _: () = msg_send![&*pin, setPosition: Vector3(view.map(f64::from))];
                    add(&pin);
                }
                add(&light(SCNLightTypeAmbient, 350.));
                let sun = light(SCNLightTypeDirectional, 750.);
                // A light shines down its -Z axis.
                let _: () = msg_send![&*sun, lookAt: Vector3([0.4, -0.6, -0.69])];
                add(&sun);
                let lens: Object = msg_send![class!(SCNCamera), camera];
                let _: () = msg_send![&*lens, setProjectionTransform: projection(camera)];
                let eye = node(None);
                let _: () = msg_send![&*eye, setCamera: &*lens];
                let z = if camera.perspective { 3. } else { 50. };
                let _: () = msg_send![&*eye, setPosition: Vector3([0., 0., z])];
                add(&eye);
                let none: Option<&AnyObject> = None;
                let renderer: Option<Object> = msg_send![
                    class!(SCNRenderer),
                    rendererWithDevice: none,
                    options: none
                ];
                let renderer = renderer.ok_or("SceneKit is unavailable.")?;
                let _: () = msg_send![&*renderer, setScene: &*scene];
                let _: () = msg_send![&*renderer, setPointOfView: &*eye];
                let extent = CGSize::new(size as f64, size as f64);
                let image: Option<Object> = msg_send![
                    &*renderer,
                    snapshotAtTime: 0f64,
                    withSize: extent,
                    antialiasingMode: 2usize
                ];
                let image = image.ok_or("SceneKit produced no frame.")?;
                let image: *const CGImage = msg_send![
                    &*image,
                    CGImageForProposedRect: std::ptr::null_mut::<CGRect>(),
                    context: none,
                    hints: none
                ];
                let image = image.as_ref().ok_or("SceneKit produced no frame.")?;
                pixels(image, size)
            }
        })
    }

    /// Straight-alpha RGBA, top row first.
    fn pixels(image: &CGImage, size: usize) -> Result<Vec<u8>, &'static str> {
        let mut frame = vec![0u8; size * size * 4];
        let space = CGColorSpace::new_device_rgb().ok_or("No color space.")?;
        // SAFETY: the buffer is exactly `size` rows of `size * 4` bytes and
        // outlives the context.
        let context = unsafe {
            CGBitmapContextCreate(
                frame.as_mut_ptr().cast(),
                size,
                size,
                8,
                size * 4,
                Some(&space),
                CGImageAlphaInfo::PremultipliedLast.0,
            )
        }
        .ok_or("No bitmap context.")?;
        let rect = CGRect::new(CGPoint::new(0., 0.), CGSize::new(size as f64, size as f64));
        CGContext::draw_image(Some(&context), rect, Some(image));
        drop(context);
        for pixel in frame.chunks_exact_mut(4) {
            let alpha = u32::from(pixel[3]);
            if alpha > 0 && alpha < 255 {
                for c in &mut pixel[..3] {
                    *c = (u32::from(*c) * 255 / alpha).min(255) as u8;
                }
            }
        }
        Ok(frame)
    }

    #[cfg(test)]
    mod tests;
}
