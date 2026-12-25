// RealityKit and Metal ray tracing frames for the 3D viewport. Both take
// normalized scene space (centered, unit radius) and the viewport camera, and
// write pixels into memory owned by the caller. RealityKit is Swift-only,
// which is why this file exists.
import AppKit
@preconcurrency import Metal
import RealityKit
import simd

/// The camera as `view[17]`: three scene-space rows of view axes, the orbit
/// target, then scale, pan x, pan y, perspective flag and sides
/// flag. Matches `apple::view` in Rust.
struct View {
    let axes: simd_float3x3
    let target: SIMD3<Float>
    let scale: Float
    let pan: SIMD2<Float>
    let perspective: Bool
    let doubleSided: Bool

    init(_ v: UnsafePointer<Float>) {
        axes = simd_float3x3(
            SIMD3(v[0], v[1], v[2]), SIMD3(v[3], v[4], v[5]), SIMD3(v[6], v[7], v[8]))
        target = SIMD3(v[9], v[10], v[11])
        scale = v[12]
        pan = SIMD2(v[13], v[14])
        perspective = v[15] != 0
        doubleSided = v[16] != 0
    }
}

// MARK: - RealityKit

@available(macOS 15.0, *)
@MainActor
final class RealityScene {
    let renderer: RealityRenderer
    let root = Entity()
    let camera = Entity()
    var models: [(ModelEntity, PhysicallyBasedMaterial)] = []
    let device: MTLDevice

    init(_ meshes: [MeshResource], colors: [SIMD4<Float>]) throws {
        guard let device = MTLCreateSystemDefaultDevice() else { throw CancellationError() }
        self.device = device
        renderer = try RealityRenderer()
        for (mesh, color) in zip(meshes, colors) {
            var material = PhysicallyBasedMaterial()
            let tint = CGColor(
                srgbRed: CGFloat(color.x), green: CGFloat(color.y), blue: CGFloat(color.z),
                alpha: 1)
            material.baseColor = .init(tint: NSColor(cgColor: tint) ?? .white)
            material.roughness = 0.55
            material.metallic = 0.0
            let model = ModelEntity(mesh: mesh, materials: [material])
            root.addChild(model)
            models.append((model, material))
        }
        renderer.entities.append(root)
        // Lights stay with the viewer, as in the other renderers.
        for (from, intensity) in [
            (SIMD3<Float>(-0.4, 0.6, 0.69), Float(3500)), (SIMD3<Float>(0.6, -0.2, 0.75), 1400),
        ] {
            let light = DirectionalLight()
            light.light.intensity = intensity
            light.look(at: .zero, from: from, relativeTo: nil)
            renderer.entities.append(light)
        }
        renderer.entities.append(camera)
        renderer.activeCamera = camera
    }

    func render(_ view: View, size: Int, done: @escaping ([UInt8]?) -> Void) {
        for (model, material) in models {
            var material = material
            material.faceCulling = view.doubleSided ? .none : .back
            model.model?.materials = [material]
        }
        var toView = simd_float4x4(1)
        let rotate = view.axes.transpose
        for i in 0..<3 { toView[i] = SIMD4(rotate[i], 0) }
        toView[3] = SIMD4(-(rotate * view.target), 1)
        root.transform = Transform(matrix: toView)
        // Reversed depth, 1 at the near plane.
        let near: Float = 0.05
        let far: Float = 100
        let k = 0.9 * view.scale
        var m = simd_float4x4(0)
        if view.perspective {
            m[0][0] = 3 * k
            m[1][1] = 3 * k
            m[2] = SIMD4(-2 * view.pan.x, 2 * view.pan.y, near / (far - near), -1)
            m[3][2] = far * near / (far - near)
        } else {
            m[0][0] = k
            m[1][1] = k
            m[2][2] = 1 / (far - near)
            m[3] = SIMD4(2 * view.pan.x, -2 * view.pan.y, far / (far - near), 1)
        }
        camera.components.set(ProjectiveTransformCameraComponent(projectionMatrix: m))
        camera.position = [0, 0, view.perspective ? 3 : 50]
        let descriptor = MTLTextureDescriptor.texture2DDescriptor(
            pixelFormat: .rgba8Unorm_srgb, width: size, height: size, mipmapped: false)
        descriptor.usage = [.renderTarget, .shaderRead]
        descriptor.storageMode = .shared
        guard let texture = device.makeTexture(descriptor: descriptor),
            let output = try? RealityRenderer.CameraOutput(
                .singleProjection(colorTexture: texture))
        else { return done(nil) }
        do {
            // Named on purpose: a trailing closure would bind to
            // `whenScheduled` and read the texture before it is drawn.
            try renderer.updateAndRender(
                deltaTime: 0, cameraOutput: output,
                onComplete: { _ in
                    var pixels = [UInt8](repeating: 0, count: size * size * 4)
                    texture.getBytes(
                        &pixels, bytesPerRow: size * 4,
                        from: MTLRegionMake2D(0, 0, size, size), mipmapLevel: 0)
                    done(pixels)
                })
        } catch { done(nil) }
    }
}

final class Reply<T>: @unchecked Sendable {
    private let lock = NSLock()
    private var value: T?
    private var abandoned = false
    /// Frees a value that arrives after the wait gave up.
    private let discard: (T) -> Void
    let ready = DispatchSemaphore(value: 0)
    init(discard: @escaping (T) -> Void = { _ in }) { self.discard = discard }
    func send(_ value: T?) {
        lock.lock()
        let late = abandoned
        if !late { self.value = value }
        lock.unlock()
        if late, let value { discard(value) }
        ready.signal()
    }
    private func take(abandon: Bool) -> T? {
        lock.lock()
        defer { lock.unlock() }
        if value == nil && abandon { abandoned = true }
        return value
    }
    /// Waits off the main thread, or keeps the main run loop turning on it.
    func wait(seconds: Double = 20) -> T? {
        let limit = Date(timeIntervalSinceNow: seconds)
        if Thread.isMainThread {
            while ready.wait(timeout: .now()) == .timedOut {
                if Date() > limit { return take(abandon: true) }
                RunLoop.main.run(until: Date(timeIntervalSinceNow: 0.002))
            }
            return take(abandon: false)
        }
        return take(abandon: ready.wait(timeout: .now() + seconds) == .timedOut)
    }
}

/// RealityKit works on the main thread only. Without a running main loop
/// (a test harness) nothing would ever answer.
func mainLoopRuns() -> Bool {
    Thread.isMainThread || CFRunLoopCopyCurrentMode(CFRunLoopGetMain()) != nil
}

func triangles(_ positions: UnsafePointer<Float>, from start: Int, count: Int)
    -> ([SIMD3<Float>], [SIMD3<Float>])
{
    var points: [SIMD3<Float>] = []
    var normals: [SIMD3<Float>] = []
    points.reserveCapacity(count * 3)
    normals.reserveCapacity(count * 3)
    for t in start..<start + count {
        let p = (0..<3).map { i in
            let at = t * 9 + i * 3
            return SIMD3(positions[at], positions[at + 1], positions[at + 2])
        }
        let n = cross(p[1] - p[0], p[2] - p[0])
        let length = simd_length(n)
        let unit = length > 0 ? n / length : SIMD3(0, 0, 1)
        points.append(contentsOf: p)
        normals.append(contentsOf: [unit, unit, unit])
    }
    return (points, normals)
}

@_cdecl("omni_reality_available")
public func omniRealityAvailable() -> Bool {
    if #available(macOS 15.0, *) { return MTLCreateSystemDefaultDevice() != nil }
    return false
}

/// `counts` triangles per mesh, `colors` as four floats each.
@_cdecl("omni_reality_create")
public func omniRealityCreate(
    _ positions: UnsafePointer<Float>, _ counts: UnsafePointer<UInt32>,
    _ colors: UnsafePointer<Float>, _ meshes: Int
) -> UnsafeMutableRawPointer? {
    guard #available(macOS 15.0, *), mainLoopRuns() else { return nil }
    var descriptors: [MeshDescriptor] = []
    var tints: [SIMD4<Float>] = []
    var start = 0
    for i in 0..<meshes {
        let count = Int(counts[i])
        let (points, normals) = triangles(positions, from: start, count: count)
        var descriptor = MeshDescriptor()
        descriptor.positions = MeshBuffer(points)
        descriptor.normals = MeshBuffer(normals)
        descriptor.primitives = .triangles((0..<UInt32(count * 3)).map { $0 })
        descriptors.append(descriptor)
        tints.append(SIMD4(colors[i * 4], colors[i * 4 + 1], colors[i * 4 + 2], 1))
        start += count
    }
    let reply = Reply<UnsafeMutableRawPointer> { Unmanaged<AnyObject>.fromOpaque($0).release() }
    Task { @MainActor [descriptors, tints] in
        // The async initializer builds meshes without holding the main thread.
        var resources: [MeshResource] = []
        for descriptor in descriptors {
            guard let mesh = try? await MeshResource(from: [descriptor]) else {
                return reply.send(nil)
            }
            resources.append(mesh)
        }
        let scene = try? RealityScene(resources, colors: tints)
        reply.send(scene.map { Unmanaged.passRetained($0).toOpaque() })
    }
    return reply.wait()
}

/// For the tests: whether a value sent after the wait gave up is freed, and
/// one sent in time is not. Call off the main thread.
@_cdecl("omni_reply_frees_late_values")
public func omniReplyFreesLateValues() -> Bool {
    var freed: [Int] = []
    let late = Reply<Int> { freed.append($0) }
    guard late.wait(seconds: 0) == nil else { return false }
    late.send(1)
    let prompt = Reply<Int> { freed.append($0) }
    prompt.send(2)
    return prompt.wait(seconds: 0) == 2 && freed == [1]
}

@_cdecl("omni_reality_render")
public func omniRealityRender(
    _ handle: UnsafeMutableRawPointer, _ view: UnsafePointer<Float>, _ size: Int,
    _ out: UnsafeMutablePointer<UInt8>
) -> Bool {
    guard #available(macOS 15.0, *), mainLoopRuns() else { return false }
    let view = View(view)
    let reply = Reply<[UInt8]>()
    // Held until the frame is done, even if the wait below gives up.
    let scene = Unmanaged<AnyObject>.fromOpaque(handle).takeUnretainedValue()
    DispatchQueue.main.async {
        MainActor.assumeIsolated {
            guard let scene = scene as? RealityScene else { return reply.send(nil) }
            scene.render(view, size: size) { reply.send($0) }
        }
    }
    guard let pixels = reply.wait() else { return false }
    pixels.withUnsafeBufferPointer { out.update(from: $0.baseAddress!, count: $0.count) }
    return true
}

@_cdecl("omni_reality_destroy")
public func omniRealityDestroy(_ handle: UnsafeMutableRawPointer) {
    // The scene must go away on the main thread too.
    let address = Int(bitPattern: handle)
    DispatchQueue.main.async {
        guard let handle = UnsafeMutableRawPointer(bitPattern: address) else { return }
        Unmanaged<AnyObject>.fromOpaque(handle).release()
    }
}

// MARK: - Metal ray tracing

/// A path tracer: sun with soft shadows, sky light and two diffuse bounces.
let rayTracingSource = """
#include <metal_stdlib>
using namespace metal;
using namespace metal::raytracing;

struct Params {
    float4 axes[3];
    float4 target;
    float4 lens;   // scale, pan x, pan y, perspective
    uint4 frame;   // size, samples, first sample, double sided
};

static float random(thread uint &state) {
    state = state * 747796405u + 2891336453u;
    uint word = ((state >> ((state >> 28) + 4u)) ^ state) * 277803737u;
    return float((word >> 22) ^ word) / 4294967296.0;
}

static float3 around(float3 n, float spread, thread uint &state) {
    // Cosine-weighted for spread 1, a narrow cone for less.
    float r = sqrt(random(state)) * spread;
    float phi = 6.2831853 * random(state);
    float3 up = abs(n.z) < 0.9 ? float3(0, 0, 1) : float3(1, 0, 0);
    float3 t = normalize(cross(up, n));
    float3 b = cross(n, t);
    return normalize(t * (r * cos(phi)) + b * (r * sin(phi)) + n * sqrt(max(0.0, 1 - r * r)));
}

kernel void trace(uint2 at [[thread_position_in_grid]],
                  constant Params &p [[buffer(0)]],
                  primitive_acceleration_structure scene [[buffer(1)]],
                  const device packed_float3 *points [[buffer(2)]],
                  const device packed_float3 *colors [[buffer(3)]],
                  device float4 *sum [[buffer(4)]]) {
    uint size = p.frame.x;
    float3x3 toScene = float3x3(p.axes[0].xyz, p.axes[1].xyz, p.axes[2].xyz);
    float3 sun = toScene * normalize(float3(-0.4, 0.6, 0.69));
    float3 skyUp = toScene * float3(0, 1, 0);
    intersector<triangle_data> hitter;
    hitter.assume_geometry_type(geometry_type::triangle);
    float4 total = 0;
    for (uint s = 0; s < p.frame.y; s++) {
        uint state = (at.y * size + at.x) * 9781u + (p.frame.z + s) * 6271u + 1u;
        random(state);
        float2 pixel = (float2(at) + float2(random(state), random(state))) / float(size);
        float a = (pixel.x - 0.5 - p.lens.y) / (0.45 * p.lens.x);
        float b = (0.5 + p.lens.z - pixel.y) / (0.45 * p.lens.x);
        ray r;
        if (p.lens.w != 0) {
            r.origin = float3(0, 0, 3);
            r.direction = normalize(float3(a, b, -3));
        } else {
            r.origin = float3(a, b, 50);
            r.direction = float3(0, 0, -1);
        }
        r.origin = toScene * r.origin + p.target.xyz;
        r.direction = toScene * r.direction;
        r.min_distance = 0.01;
        r.max_distance = INFINITY;
        float3 light = 0, through = 1;
        bool covered = false;
        for (uint bounce = 0; bounce < 3; bounce++) {
            hitter.accept_any_intersection(false);
            // Metal judges winding in a left-handed space: this makes faces
            // that are counterclockwise to the viewer the front.
            hitter.set_triangle_front_facing_winding(winding::clockwise);
            hitter.set_triangle_cull_mode(
                bounce == 0 && p.frame.w == 0 ? triangle_cull_mode::back : triangle_cull_mode::none);
            auto hit = hitter.intersect(r, scene);
            if (hit.type == intersection_type::none) {
                if (bounce > 0) {
                    float h = dot(r.direction, skyUp) * 0.5 + 0.5;
                    light += through * mix(float3(0.35), float3(0.75, 0.8, 0.9), h);
                }
                break;
            }
            covered = true;
            uint i = hit.primitive_id;
            float3 v0 = points[i * 3], v1 = points[i * 3 + 1], v2 = points[i * 3 + 2];
            float3 n = normalize(cross(v1 - v0, v2 - v0));
            if (dot(n, r.direction) > 0) n = -n;
            through *= float3(colors[i]);
            float3 where = r.origin + r.direction * hit.distance + n * 1e-4;
            ray shadow;
            shadow.origin = where;
            shadow.direction = around(sun, 0.04, state);
            shadow.min_distance = 1e-4;
            shadow.max_distance = INFINITY;
            float facing = dot(n, shadow.direction);
            if (facing > 0) {
                hitter.set_triangle_cull_mode(triangle_cull_mode::none);
                hitter.accept_any_intersection(true);
                if (hitter.intersect(shadow, scene).type == intersection_type::none)
                    light += through * facing * 0.7;
            }
            r.origin = where;
            r.direction = around(n, 1, state);
            r.min_distance = 1e-4;
        }
        if (covered) total += float4(light, 1);
    }
    uint index = at.y * size + at.x;
    sum[index] += total;
}
"""

struct TraceParams {
    var axes: (SIMD4<Float>, SIMD4<Float>, SIMD4<Float>)
    var target: SIMD4<Float>
    var lens: SIMD4<Float>
    var frame: SIMD4<UInt32>
}

final class TracedScene {
    let device: MTLDevice
    let queue: MTLCommandQueue
    let pipeline: MTLComputePipelineState
    let structure: MTLAccelerationStructure
    let points: MTLBuffer
    let colors: MTLBuffer

    init?(_ positions: UnsafePointer<Float>, _ albedo: UnsafePointer<Float>, _ count: Int) {
        guard let device = MTLCreateSystemDefaultDevice(), device.supportsRaytracing,
            let queue = device.makeCommandQueue(),
            let points = device.makeBuffer(bytes: positions, length: count * 36),
            let colors = device.makeBuffer(bytes: albedo, length: count * 12),
            let library = try? device.makeLibrary(source: rayTracingSource, options: nil),
            let function = library.makeFunction(name: "trace"),
            let pipeline = try? device.makeComputePipelineState(function: function)
        else { return nil }
        let geometry = MTLAccelerationStructureTriangleGeometryDescriptor()
        geometry.vertexBuffer = points
        geometry.vertexStride = 12
        geometry.triangleCount = count
        geometry.opaque = true
        let descriptor = MTLPrimitiveAccelerationStructureDescriptor()
        descriptor.geometryDescriptors = [geometry]
        let sizes = device.accelerationStructureSizes(descriptor: descriptor)
        guard
            let structure = device.makeAccelerationStructure(
                size: sizes.accelerationStructureSize),
            let scratch = device.makeBuffer(
                length: sizes.buildScratchBufferSize, options: .storageModePrivate),
            let commands = queue.makeCommandBuffer(),
            let encoder = commands.makeAccelerationStructureCommandEncoder()
        else { return nil }
        encoder.build(
            accelerationStructure: structure, descriptor: descriptor, scratchBuffer: scratch,
            scratchBufferOffset: 0)
        encoder.endEncoding()
        commands.commit()
        commands.waitUntilCompleted()
        guard commands.status == .completed else { return nil }
        self.device = device
        self.queue = queue
        self.pipeline = pipeline
        self.structure = structure
        self.points = points
        self.colors = colors
    }

    /// Adds `samples` paths per pixel into `out`: linear light, then coverage.
    func render(_ view: View, size: Int, samples: Int, out: UnsafeMutablePointer<Float>) -> Bool {
        guard let sum = device.makeBuffer(length: size * size * 16) else { return false }
        memset(sum.contents(), 0, sum.length)
        let batch = 8
        // Short command buffers keep the rest of the desktop responsive.
        for first in stride(from: 0, to: samples, by: batch) {
            var params = TraceParams(
                axes: (
                    SIMD4(view.axes[0], 0), SIMD4(view.axes[1], 0), SIMD4(view.axes[2], 0)
                ),
                target: SIMD4(view.target, 0),
                lens: SIMD4(view.scale, view.pan.x, view.pan.y, view.perspective ? 1 : 0),
                frame: SIMD4(
                    UInt32(size), UInt32(min(batch, samples - first)), UInt32(first),
                    view.doubleSided ? 1 : 0))
            guard let commands = queue.makeCommandBuffer(),
                let encoder = commands.makeComputeCommandEncoder()
            else { return false }
            encoder.setComputePipelineState(pipeline)
            encoder.setBytes(&params, length: MemoryLayout<TraceParams>.stride, index: 0)
            encoder.setAccelerationStructure(structure, bufferIndex: 1)
            encoder.setBuffer(points, offset: 0, index: 2)
            encoder.setBuffer(colors, offset: 0, index: 3)
            encoder.setBuffer(sum, offset: 0, index: 4)
            encoder.dispatchThreads(
                MTLSize(width: size, height: size, depth: 1),
                threadsPerThreadgroup: MTLSize(width: 8, height: 8, depth: 1))
            encoder.endEncoding()
            commands.commit()
            commands.waitUntilCompleted()
            guard commands.status == .completed else { return false }
        }
        memcpy(out, sum.contents(), sum.length)
        return true
    }
}

@_cdecl("omni_trace_available")
public func omniTraceAvailable() -> Bool {
    MTLCreateSystemDefaultDevice()?.supportsRaytracing ?? false
}

/// `albedo` holds three linear floats per triangle.
@_cdecl("omni_trace_create")
public func omniTraceCreate(
    _ positions: UnsafePointer<Float>, _ albedo: UnsafePointer<Float>, _ count: Int
) -> UnsafeMutableRawPointer? {
    TracedScene(positions, albedo, count).map { Unmanaged.passRetained($0).toOpaque() }
}

@_cdecl("omni_trace_render")
public func omniTraceRender(
    _ handle: UnsafeMutableRawPointer, _ view: UnsafePointer<Float>, _ size: Int, _ samples: Int,
    _ out: UnsafeMutablePointer<Float>
) -> Bool {
    Unmanaged<TracedScene>.fromOpaque(handle).takeUnretainedValue()
        .render(View(view), size: size, samples: samples, out: out)
}

@_cdecl("omni_trace_destroy")
public func omniTraceDestroy(_ handle: UnsafeMutableRawPointer) {
    Unmanaged<TracedScene>.fromOpaque(handle).release()
}
