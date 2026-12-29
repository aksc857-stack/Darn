//! Structures from the engine's records to what rays hit in them: built, brought up to date, made smaller, traced, and the corners of what was
//! hit looked up.
use super::super::super::rays::{ALLOW_COMPACTION, ALLOW_UPDATE, Inputs, TOP};
use super::super::super::records;
use super::*;

const TRACES: u64 = 0x7ace;
/// A ray for each of eight places along x, two apart. For each: how far away it hit and what (a hundred numbers of instances, geometries and
/// triangles), and the hit triangle's corners as they are kept in the pool.
const RAYS: &str = "
    RaytracingAccelerationStructure scene : register(t248, space1);
    RWByteAddressBuffer places : register(u248, space1);
    RWByteAddressBuffer pool : register(u254, space1);
    RWByteAddressBuffer o : register(u4, space1);
    [numthreads(8, 1, 1)] void main(uint n : SV_DispatchThreadID) {
        RayDesc ray;
        ray.Origin = float3(2 * n + 0.25, 0.25, -10);
        ray.Direction = float3(0, 0, 1);
        ray.TMin = 0;
        ray.TMax = 1000;
        RayQuery<RAY_FLAG_FORCE_OPAQUE> q;
        q.TraceRayInline(scene, 0, 0xff, ray);
        q.Proceed();
        uint2 hit = 0;
        float3 corner[3] = { float3(0, 0, 0), float3(0, 0, 0), float3(0, 0, 0) };
        uint all = 0;
        if (q.CommittedStatus() == COMMITTED_TRIANGLE_HIT) {
            uint g = q.CommittedGeometryIndex(), t = q.CommittedPrimitiveIndex();
            hit = uint2(asuint(q.CommittedRayT()), q.CommittedInstanceID() * 10000 + g * 100 + t);
            uint at = places.Load(4 * q.CommittedInstanceIndex());
            if (at == 0xffffffff) all = 0xffffffff;
            else {
                uint count = pool.Load(at), first = pool.Load(at + 4 + 4 * g);
                all = pool.Load(at + 4 + 4 * count);
                for (uint c = 0; c < 3; ++c) corner[c] = asfloat(pool.Load3(at + 4 * (count + 2) + 36 * (first + t) + 12 * c));
            }
        }
        o.Store2(48 * n, hit);
        o.Store(48 * n + 8, all);
        for (uint c = 0; c < 3; ++c) o.Store3(48 * n + 12 + 12 * c, asuint(corner[c]));
    }";

#[derive(Debug, PartialEq, Clone, Copy)]
struct Hit {
    far: f32,
    what: u32,
    all: u32,
    corners: [[f32; 3]; 3],
}
const MISS: Hit = Hit { far: 0.0, what: 0, all: 0, corners: [[0.0; 3]; 3] };

/// Where the test has its things, behind [`HIGH`].
const INSTANCES: u64 = HIGH + 0x4000;
const SIZES: u64 = RESULTS + 0x4000;

struct Scene {
    d: Desk,
    program: usize,
}

impl Scene {
    fn new() -> Option<Scene> {
        let code = compiled("cs_6_6", RAYS)?;
        let data = Data {
            stage: COMPUTE,
            roots: [vec![], vec![248], vec![ROOT_UAV, 248, 254]],
            raw_srvs: vec![[248, u32::from(TABLE_A), 1, 1]],
            ..Data::default()
        };
        let object = Object { programs: vec![(5, TRACES)], parts: vec![] };
        let mut d = Desk::new("rays", &[(TRACES, 3, 0, data.written(), code)], &[object])?;
        let table = d.layout(2, &[(3, 1)], &[], &[]);
        let program = d.m.take(0x130);
        put(program + 0x108, [0xffu8, 0xff, TABLE_A, 0xff]);
        put(program + 0xe8 + 16, table);
        put(program + 0x10e, [CONSTANTS, 1]);
        put(program + 0x112, [ROOT_UAV, 1]);
        put(program + 0x120, 1usize);
        d.set(at::PROGRAM, program);
        let (_, _, _, unordered) = Pipe::Compute.values();
        d.set(unordered, RESULTS);
        Some(Scene { d, program })
    }

    /// A geometry of triangles in the engine's own words.
    fn geometry(&self, formats: [u32; 2], counts: [u32; 2], transform: u64, numbers_at: u64, corners_at: u64, stride: u64) -> [u64; 7] {
        let both = |a: [u32; 2]| u64::from(a[0]) | u64::from(a[1]) << 32;
        [1 << 32, transform, both(formats), both(counts), numbers_at, corners_at, stride]
    }

    /// The engine's record of a structure, and memory for it as the engine takes it.
    fn record(&mut self, flags: u32, geometries: &[[u64; 7]], size_to: usize) -> (usize, u64) {
        let list = self.d.m.take(56 * geometries.len());
        geometries.iter().enumerate().for_each(|(i, g)| put(list + 56 * i, *g));
        self.record_of(Inputs::new(1, flags, geometries.len() as u32, list as u64), size_to)
    }

    fn record_of(&mut self, of: Inputs, size_to: usize) -> (usize, u64) {
        let record = self.d.m.take(0x40);
        put(record + 0x20, size_to);
        put(record + 0x28, of);
        // SAFETY: what was just written.
        let sizes = unsafe { self.d.r.rays.sizes_of(record + 0x28) };
        put(record, sizes);
        (record, self.d.r.rays.take(sizes[0]).expect("memory for a structure"))
    }

    /// A buffer of the engine's that takes a size.
    fn size_object(&mut self, at: u64) -> usize {
        let object = self.d.m.take(0x40);
        put(object + 0x38, at);
        object
    }

    /// Instances (an identity moved along x, its number, its structure) and a structure of them, bound to the program.
    fn top(&mut self, instances: &[(f32, u32, u64)]) -> u64 {
        let (record, to) = self.record_of(Inputs::new(TOP, 8, instances.len() as u32, INSTANCES), 0);
        self.top_at(record, to, instances);
        to
    }

    /// The same where there is memory for it already.
    fn top_at(&mut self, record: usize, to: u64, instances: &[(f32, u32, u64)]) {
        for (i, &(x, number, of)) in instances.iter().enumerate() {
            let rows = [1.0, 0.0, 0.0, x, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0].map(f32::to_bits);
            let mut words = rows.to_vec();
            words.extend([number | 0xff << 24, 0, of as u32, (of >> 32) as u32]);
            self.d.write(INSTANCES + 64 * i as u64, &words);
        }
        // SAFETY: records of the test's.
        unsafe { self.d.rec.build(&[record], &[to], &[]) };
        self.show(to);
    }

    /// The view of a structure, bound to the program.
    fn show(&mut self, at: u64) {
        let mut desc = [0u32; 10];
        (desc[1], desc[4], desc[5]) = (11, at as u32, (at >> 32) as u32);
        let words = records::of_object(false, Name::default(), Some(&desc), records::NOWHERE).expect("a view of a structure");
        assert_eq!(records::structure_of(&words), Some(at));
        let record = self.d.m.of(words);
        self.d.bind(0, 3, record);
        self.d.raise(engine::DISPATCH_MASK);
    }

    fn hits(&mut self) -> Vec<Hit> {
        // SAFETY: the context is as the engine leaves it before a dispatch, and this is its thread.
        unsafe { self.d.rec.dispatch([1, 1, 1], None) };
        let float = |w: &u32| f32::from_bits(*w);
        let hit = |w: &[u32]| Hit { far: float(&w[0]), what: w[1], all: w[2], corners: std::array::from_fn(|c| std::array::from_fn(|i| float(&w[3 + 3 * c + i]))) };
        self.d.results(96).chunks(12).map(hit).collect()
    }
}

/// A triangle over the first ray's place, `x` to the right, `z` away, with its corners in this order.
fn corners(x: f32, z: f32) -> [[f32; 3]; 3] {
    [[x, 0.0, z], [x + 1.0, 0.0, z], [x, 1.0, z]]
}
fn hit(what: u32, z: f32, all: u32, x: f32) -> Hit {
    Hit { far: z + 10.0, what, all, corners: corners(x, z) }
}

#[test]
fn rays_hit_what_the_engine_described() {
    rays_hit_what_was_described();
}

/// The same with the care AMD's driver wants, which changes nothing of what is hit.
#[test]
fn rays_hit_what_the_engine_described_on_a_card_of_amds() {
    use super::super::super::card::{Radeon, TEST_RADEON};
    TEST_RADEON.set(Some(Radeon::Rdna2));
    rays_hit_what_was_described();
}

fn rays_hit_what_was_described() {
    let Some(mut s) = Scene::new() else { return };
    // Nothing is shown, and then something nobody built: rays hit nothing.
    assert_eq!(s.hits(), [MISS; 8]);
    let unbuilt = s.d.r.rays.take(4096).expect("memory for a structure");
    s.show(unbuilt);
    assert_eq!((s.hits(), s.d.r.rays.counts.early.load(Relaxed)), (vec![MISS; 8], 1));
    s.d.quiet();
    let floats = |c: &[[f32; 3]]| c.iter().flatten().map(|f| f.to_bits()).collect::<Vec<_>>();

    // Plain: two triangles in one geometry, and one in another, moved by a transform of the record's (3 to the right and 1 away).
    let (plain, numbers) = (HIGH + 0x100, HIGH + 0x400);
    s.d.write(plain, &floats(&[corners(0.0, 5.0), corners(2.0, 6.0)].concat()));
    s.d.write(numbers, &[1 << 16, 2 | 3 << 16, 4 | 5 << 16]);
    let moved = s.d.m.of([1.0f32, 0.0, 0.0, 4.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 1.0]);
    let first = s.geometry([57, 6], [6, 6], 0, numbers, plain, 12);
    let second = s.geometry([0, 6], [0, 3], moved as u64, 0, plain, 12);
    let flags = ALLOW_UPDATE | ALLOW_COMPACTION | 4;
    let size = s.size_object(SIZES);
    s.d.write(SIZES, &[77, 77]);
    let (a, a_at) = s.record(flags, &[first, second], size);
    // The console's: small corners behind their head (z, y, x in steps), triangles packed in two blocks.
    let small = HIGH + 0x800;
    let head = [1.0f32.to_bits(), 0, (-1f32).to_bits(), 0, 0.5f32.to_bits(), 0.25f32.to_bits(), 1f32.to_bits(), 0];
    let one = |[x, y, z]: [f32; 3]| {
        let n = [((z - 1.0) / 0.5) as u32, (y / 0.25) as u32, (x + 1.0) as u32];
        [n[0] << 8 | n[1] & 0xff, n[2] << 16 | n[1] >> 8]
    };
    s.d.write(small, &head);
    let own: Vec<u32> = [corners(0.0, 3.0), corners(1.0, 4.0)].concat().into_iter().flat_map(one).collect();
    s.d.write(small + 32, &own);
    let packed = HIGH + 0xc04;
    // Two blocks: the numbers of the first begin at 1, those of the second at 4. Triangle 0 from the second, 1 from the first.
    let blocks = [2, 2, 9, 0, 1, 0, 0, 0, 4, 0, 0, 1 << 21 | 1 << 7 | 2 << 14, 1 << 7 | 2 << 14];
    s.d.write(packed, &blocks);
    s.d.write(packed + 52, &[7, 1 | 2 << 16, 3 | 4 << 16, 5]);
    let own = s.geometry([53, 16], [6, 6], 0, packed, small + 32, 8);
    let (b, b_at) = s.record(4, &[own], 0);
    // SAFETY: records of the test's.
    unsafe { s.d.rec.build(&[a, b], &[a_at, b_at], &[0, 0]) };
    s.top(&[(0.0, 1, a_at), (8.0, 2, b_at), (12.0, 3, 0)]);
    let want = [
        hit(10000, 5.0, 3, 0.0),
        hit(10001, 6.0, 3, 2.0),
        // (What is kept is where it lies in its structure: moved by the geometry's transform, not by the instance's.)
        hit(10100, 6.0, 3, 4.0),
        MISS,
        Hit { corners: corners(0.0, 3.0), ..hit(20001, 3.0, 2, 0.0) },
        MISS,
        MISS,
        MISS,
    ];
    // Numbers of the packed ones: block 0 from 1 on: 1, 2, 3 (of 0-based corners 1, 2, 3); block 1 from 4 on.
    let got = s.hits();
    assert_eq!(got[..4], want[..4]);
    assert!(got[4].what / 10000 == 2 && got[4].all == 2, "{:?}", got[4]);
    assert_eq!(got[5..], want[5..]);
    // SAFETY: a program of the test's.
    assert_eq!(unsafe { get::<usize>(s.program + 0x120) }, 1);

    // Its smaller size is where the engine reads it, for the one that can be.
    let size = s.d.memory(SIZES, 2);
    // SAFETY: the record of the test's.
    let whole = unsafe { get::<u64>(a) };
    assert!(size[1] == 0 && size[0] > 0x40 && u64::from(size[0]) <= whole, "{size:?} of {whole}");

    // Moved corners: brought up to date.
    s.d.write(plain, &floats(&corners(0.0, 7.5)));
    // SAFETY: as above.
    unsafe { s.d.rec.build(&[a], &[a_at], &[1]) };
    s.top(&[(0.0, 1, a_at)]);
    let got = s.hits();
    assert_eq!((got[0], got[1], got[2]), (hit(10000, 7.5, 3, 0.0), want[1], hit(10100, 8.5, 3, 4.0)));

    // Made smaller; the first one goes. It can still be brought up to date.
    let small = s.d.r.rays.take(size[0].into()).unwrap();
    // SAFETY: as above.
    unsafe { s.d.rec.make_small(&[a_at], &[small]) };
    s.top(&[(0.0, 4, small)]);
    let got = s.hits();
    assert_eq!((got[0], got[1]), (hit(40000, 7.5, 3, 0.0), Hit { what: 40001, ..want[1] }));
    assert!(s.d.r.rays.given_back(a_at, ""));
    (0..8).for_each(|_| s.d.r.frame());
    s.d.write(plain, &floats(&corners(0.0, 2.0)));
    // SAFETY: as above.
    unsafe { s.d.rec.build(&[a], &[small], &[1]) };
    s.top(&[(2.0, 5, small)]);
    let got = s.hits();
    assert_eq!((got[0], got[1]), (MISS, hit(50000, 2.0, 3, 0.0)));
    s.d.rec.tell();
    let line = s.d.r.rays.line();
    assert!(line.contains("2 built (0 of the game's files, 0 in place of an update), 2 brought up to date, 4 of instances (6 instances), 1 made smaller; 2 buffers unpacked"), "{line}");

    // Instances the card's builder must not see (it may never come back from them): of a structure that was given back, of memory nothing was
    // built in, of an address that is not ours or in the middle of ours, and one that lies nowhere. The good one behind them is hit.
    let unbuilt = s.d.r.rays.take(0x1000).unwrap();
    s.top(&[(0.0, 1, a_at), (0.0, 2, unbuilt), (0.0, 3, HIGH), (0.0, 4, small + 8), (f32::NAN, 5, small), (2.0, 6, small)]);
    let got = s.hits();
    assert_eq!((got[0], got[1]), (MISS, hit(60000, 2.0, 3, 0.0)));
    s.d.rec.segment();
    s.d.quiet();
}

// Compare a weighted estimate to the exact CPU sum over a population of
// world cells. The blue lamp is occluded. Drawing it contributes zero.
#[cfg(feature = "vipt")]
#[test]
fn weighted_lamp_races_keep_the_visible_energy_and_ignore_compaction_order() {
    use crate::render::{passes, rays, testgpu::Gpu};
    let Some(gpu) = Gpu::get() else { return };
    let shader = concat!(
        "#define WEIGHTED_LAMPS\n",
        include_str!("../../shaders/vipt_weights.hlsli"),
        r#"
        RWByteAddressBuffer output : register(u0, space1);
        [numthreads(64,1,1)] void main(uint i : SV_DispatchThreadID) {
            float3 world = float3(i&63u,(i>>6)&31u,i>>11) - float3(32,16,8);
            Draw forward = (Draw)0, reverse = (Draw)0, left = (Draw)0, right = (Draw)0;
            [unroll] for (uint j=0; j<3; ++j) {
                Candidate q = (Candidate)0;
                q.number = 2*j;
                q.score = float(1u << j);
                offer(forward,q,world);
                // One millimetre either side of an exact world face.
                float3 epsilon = float3(0.001/8,0,0);
                offer(left,q,world-epsilon);
                offer(right,q,world+epsilon);
                q.number = 4-2*j;
                q.score = float(4u >> j);
                offer(reverse,q,world);
            }
            uint flip = uint(left.lamp.number != right.lamp.number);
            output.Store4(16*i,uint4(forward.lamp.number, reverse.lamp.number | (flip<<8),
                asuint(forward.sum / forward.lamp.score), asuint(reverse.sum / reverse.lamp.score)));
        }"#,
    );
    let Some(code) = compiled("cs_6_6", shader) else { return };
    let mut pass = passes::Pass::with_buffers(&gpu.device, &code, 1, 0, 0, [0, 1]).unwrap();
    const N: usize = 32768;
    let out = rays::own_buffer(&gpu.device, (16 * N) as u64).unwrap();
    // SAFETY: the test owns the UAV until its queue fence completes.
    let address = unsafe { out.GetGPUVirtualAddress() };
    gpu.run(|list| {
        pass.run_with(&gpu.device, list, &[0], &[], &[], &[address], [N as u32 / 64, 1]);
        rays::barrier(list);
    });
    let bytes = gpu.read_buffer(&out, 0, (16 * N) as u64);
    let mut changed = 0;
    let mut seen = [0; 3];
    let mut mean = [0.; 3];
    let full = [1., 2., 0.];
    for record in bytes.chunks_exact(16) {
        let word = |i: usize| u32::from_le_bytes(record[i..i + 4].try_into().unwrap());
        changed += word(4) >> 8;
        assert_eq!(word(0), word(4) & 255);
        assert_eq!(word(8), word(12));
        let pick = word(0) as usize / 2;
        seen[pick] += 1;
        mean[pick] += full[pick] * f32::from_bits(word(8)) / N as f32;
    }
    eprintln!("VIPT 2 mm face crossings changed {changed} of {N} lamps");
    assert!(changed < 64);
    eprintln!("VIPT weighted 32768 cells {seen:?}, RGB {mean:?} vs {full:?}");
    for i in 0..3 {
        assert!((seen[i] as f32 / N as f32 - (1 << i) as f32 / 7.).abs() < 0.01);
        assert!((mean[i] - full[i]).abs() < 0.06);
    }
    assert!(gpu.complaints().is_empty());
}

// Real DXR, one receiver and two different near structures. With the
// camera looking down -X the first diffuse sample (+X at tick zero)
// hits the small plane at x=2 behind the camera. The continuation hits
// the second plane at x=-2 outside the image. Only the latter sees +X.
#[cfg(feature = "vipt")]
#[test]
fn vipt_two_bounces_use_a_second_surface_and_its_own_sun_visibility() {
    use crate::render::{
        passes::{self, Is, turn},
        rays,
    };
    let Some(mut s) = Scene::new() else { return };
    let shape = |x: f32, y: f32, z: f32| {
        let a = [x, y - 1.0, z - 1.0];
        let b = [x, y + 1.0, z - 1.0];
        let c = [x, y, z + 1.0];
        [a, b, c, a, c, b]
    };
    let first = shape(2.0, 0.0, 0.0);
    let next = shape(-2.0, 3.6, -1.8);
    let wall = shape(3.0, 3.6, -1.8);
    let mut scene = |i: u64, mesh: &[[f32; 3]], contribution: u32| {
        let at = HIGH + 0x100 + 512 * i;
        let instance = INSTANCES + 256 * i;
        s.d.write(at, &mesh.iter().flatten().map(|f| f.to_bits()).collect::<Vec<_>>());
        // Each two-sided triangle has a separate material record.
        let shapes: Vec<_> = (0..mesh.len() / 6)
            .map(|n| s.geometry([0, 6], [0, 6], 0, 0, at + n as u64 * 72, 12))
            .collect();
        let (bottom, location) = s.record(4, &shapes, 0);
        let mut words = [1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0.].map(f32::to_bits).to_vec();
        words.extend([0xff00_0000 | (5 + i as u32), contribution, location as u32, (location >> 32) as u32]);
        s.d.write(instance, &words);
        let (record, top) = s.record_of(Inputs::new(TOP, 8, 1, instance), 0);
        // SAFETY: disjoint synthetic triangle and instance records in the test arena.
        unsafe {
            s.d.rec.build(&[bottom], &[location], &[]);
            s.d.rec.build(&[record], &[top], &[]);
        }
        s.d.rec.end();
        top
    };
    let a = scene(0, &first, 0);
    // Record 1 is absent. The two known surfaces use records 0 and 2.
    let b = scene(1, &next, 2);
    let blocked = scene(2, &[next, wall].concat(), 2);
    let unsupported = scene(3, &[first, shape(0., 1.8, -0.9)].concat(), 0);
    let tilted = scene(4, &next.map(|[x, y, z]| [x + (y - 3.6), y, z]), 2);
    // At pixel 0, tick 0 the independent cosine directions intersect
    // these small patches in order. Alternate between x=2 and x=-2.
    // Only the horizontal end cap has a nonzero cosine with the sun.
    let cap = |x: f32, y, z| shape(z, y, x).map(|[z, y, x]| [x, y, z]);
    let right = scene(
        5,
        &[first, shape(2., -2.078, 5.735), shape(2., 4.525, 1.599), shape(2., 10.630, 4.692)].concat(),
        3,
    );
    let left = scene(
        6,
        &[next, shape(-2., -3.178, 1.274), shape(-2., 9.883, 0.695), cap(-2., 3.757, -0.187)].concat(),
        7,
    );
    let tiny = scene(8, &shape(0.04, 0., 0.).map(|[x, y, z]| [x, y * 0.015, z * 0.015]), 0);
    let aligned = scene(9, &shape(-0.12, 0., 0.), 2);
    let behind = scene(10, &shape(-0.2, 0., 0.), 2);
    let third = scene(7, &[first, cap(2., -2.078, 5.735)].concat(), 3);
    let blocker = scene(11, &shape(-2., 0., 0.), 2);
    // Only the opposite azimuth with squared radius 1/2 hits this patch.
    let patch = scene(12, &shape(-0.12, 0., 0.).map(|[x, y, z]| [x, y * 0.2, 0.8634 + z * 0.2]), 2);
    let gpu = &s.d.gpu;
    let device = &gpu.device;
    let r = &s.d.r.rays;
    let texture = |format| passes::texture(device, [1, 1], format).unwrap();
    let rgba = DXGI_FORMAT_R8G8B8A8_UNORM;
    let pixel = |format, data: &[u8]| {
        let tex = texture(format);
        let upload = rays::own_buffer(device, 256).unwrap();
        gpu.write_buffer(&upload, 0, data);
        gpu.copy_rows(&tex, &upload, format, [1, 1], 256, true);
        tex
    };
    let depth = pixel(DXGI_FORMAT_R32_FLOAT, &1f32.to_le_bytes());
    let normal = pixel(rgba, &[255, 0, 0, 255]);
    let face = pixel(rgba, &[0, 255, 15, 128]);
    let tint = pixel(rgba, &[64, 128, 255, 255]);
    let reads = [
        None,
        Some((&depth, DXGI_FORMAT_R32_FLOAT)),
        Some((&tint, rgba)),
        None,
        Some((&normal, rgba)),
        None,
        Some((&face, rgba)),
    ];
    let full = DXGI_FORMAT_R32G32B32A32_FLOAT;
    let diffuse = texture(full);
    let mirror = texture(full);
    let writes = [(&diffuse, full), (&mirror, full)];
    let code = include_bytes!(concat!(env!("OUT_DIR"), "/vipt_SECOND_TRACE.dxil"));
    let mut pass = passes::Pass::with_buffers(device, code, 24, 7, 2, [3, 2]).unwrap();
    let weighted = include_bytes!(concat!(env!("OUT_DIR"), "/vipt_WEIGHTED_TRACE.dxil"));
    let mut spatial = passes::Pass::with_buffers(device, weighted, 24, 7, 2, [3, 2]).unwrap();
    let weighted_proof = include_bytes!(concat!(env!("OUT_DIR"), "/vipt_WEIGHTED_PROOF.dxil"));
    let mut check = passes::Pass::with_buffers(device, weighted_proof, 24, 7, 2, [3, 2]).unwrap();
    let code = include_bytes!(concat!(env!("OUT_DIR"), "/vipt_MIRROR_TRACE.dxil"));
    let mut shiny = passes::Pass::with_buffers(device, code, 24, 7, 2, [3, 2]).unwrap();
    let surface = [0, 48, 85, 125].map(|r| (pixel(rgba, &[255, 0, 0, r]), pixel(rgba, &[255 - r, 255, 15, 128])));
    let response = pixel(rgba, &[180, 90, 50, 255]);
    let raw = [pixel(rgba, &[192, 153, 95, 255]), pixel(rgba, &[0; 4])];
    let receiver = std::cell::Cell::new((0usize, 0usize));
    let options = std::cell::Cell::new(0u32);
    let endpoint = std::cell::Cell::new(0x80010400 | 98);
    let start = secondary::MEASURED / 4;
    let lamp = start + 32768 * 4 + 16400 / 4;
    let mut header = vec![0u32; lamp + 16 + 248 * 64 + 512 * 8 + 4];
    assert_eq!(header.len() * 4, secondary::COMPARE_START as usize + 16);
    header[lamp + 8] = 1;
    header[lamp + 16..lamp + 20].copy_from_slice(&[-3., 0., 0., 0.01].map(f32::to_bits));
    header[lamp + 20..lamp + 24].copy_from_slice(&[8., 16., 4., 1.].map(f32::to_bits));
    header[lamp + 24] = 1f32.to_bits();
    let snapshot = rays::own_buffer(device, header.len() as u64 * 4).unwrap();
    let gate = rays::own_buffer(device, 48).unwrap();
    gpu.write_buffer(&gate, 32, &[0; 16]);
    #[derive(Clone, Copy)]
    enum Emitter {
        Point,
        Cells(bool),
        Weighted { eye: f32, power: f32, frame: u32, grid: bool },
        Retry(bool),
        Later(f32),
        Tube,
        Spot(f32),
        Room(bool),
        Stale,
        Missing,
    }
    let source = std::cell::Cell::new(Emitter::Point);
    let mut trace = |[left, right]: [u64; 2], mode: u32, tag: u32, valid: u32, frame: u32, light: [f32; 3]| {
        let place = |top| r.beside(top).unwrap() as u32;
        let eye = if let Emitter::Weighted { eye, .. } = source.get() { eye } else { 0. };
        gpu.write_buffer(&gate, 32, &eye.to_le_bytes());
        gpu.write_buffer(&gate, 0, &words(&[valid, 42, 43, 0, place(left), place(right), 1, 1]));
        header[lamp + 8] = 1;
        header[lamp + 9] = 0;
        header[lamp + 10] = 0;
        header[lamp + 12] = 0;
        header[lamp + 17] = 0;
        header[lamp + 27..lamp + 32].fill(0);
        let bounds = lamp + 16 + 248 * 16;
        match source.get() {
            Emitter::Point => (),
            Emitter::Cells(included) => {
                // A compact index in the last mask word. Other lamps have zero range.
                header[lamp + 8] = 248;
                header[lamp + 9] = 1;
                header.copy_within(lamp + 16..lamp + 32, lamp + 16 + 247 * 16);
                for mask in header[lamp + 16 + 248 * 64..].chunks_exact_mut(8) {
                    mask[7] = u32::from(included) << 23;
                }
            }
            Emitter::Weighted { eye, power, frame, grid } => {
                // Three visible lamps of unequal strength, one room-clipped.
                // The strongest sits behind the optional wall. Hit X=2.
                header[lamp + 8..lamp + 13].copy_from_slice(&[4, 6 | u32::from(grid), frame, 0, eye.to_bits()]);
                for i in 1..4 {
                    let pos = lamp + 16 + i * 16;
                    header.copy_within(lamp + 16..lamp + 32, pos);
                    header[pos] = (-1.5f32).to_bits();
                    header[pos + 4..pos + 7].fill([0., power, 0.25, 100.][i].to_bits());
                    header[pos + 10] = i as u32;
                }
                header[lamp + 16 + 3 * 16 + 11] = 1 << 8;
                header[bounds + 3 * 48 + 4..bounds + 3 * 48 + 8].fill(0);
                let x = ((eye + 2.) / 8.).floor() - (eye / 8.).floor();
                let cells = &mut header[lamp + 16 + 248 * 64..];
                cells.fill(0);
                cells[(4 + x as usize + 8 * 4 + 64 * 4) * 8] = if grid { 15 } else { 0 };
            }
            Emitter::Retry(enabled) => {
                // Dimmer source between the wall at -2 and the receiver.
                header[lamp + 8] = 2;
                header[lamp + 9] = u32::from(enabled) << 1;
                header.copy_within(lamp + 16..lamp + 32, lamp + 32);
                header[lamp + 32] = (-1.5f32).to_bits();
                header[lamp + 36..lamp + 39].copy_from_slice(&[1., 2., 0.5].map(f32::to_bits));
                header[lamp + 42] = 1;
            }
            Emitter::Later(x) => {
                // Both triangles face x=0. Only the second faces x=4.
                header[lamp + 16..lamp + 19].copy_from_slice(&[x, 3.6, -1.8].map(f32::to_bits));
            }
            Emitter::Tube => {
                // Centre offset by 1.5 along Y. The closest point is the same as the point light.
                header[lamp + 17] = 1.5f32.to_bits();
                header[lamp + 27] = 2;
                header[lamp + 28..lamp + 32].copy_from_slice(&[0., 1., 0., 2.].map(f32::to_bits));
            }
            Emitter::Spot(direction) => {
                header[lamp + 27] = 1;
                header[lamp + 28] = direction.to_bits();
                header[bounds] = 0x3c00;
            }
            Emitter::Room(inverted) => {
                header[lamp + 27] = (1 << 8) | (u32::from(inverted) << 16);
                header[bounds + 4..bounds + 8].copy_from_slice(&[1., 0., 0., -4.5].map(f32::to_bits));
            }
            Emitter::Stale => header[lamp + 10] = 1,
            Emitter::Missing => header[lamp + 8] = 0,
        }
        header[0] = frame;
        header[2] = 11;
        header[4..7].copy_from_slice(&light.map(f32::to_bits));
        header[7] = 1;
        header[8..11].copy_from_slice(&[8., 16., 4.].map(|v| (std::f32::consts::PI * v).to_bits()));
        header[50..52].copy_from_slice(&[4., 0.25].map(f32::to_bits));
        header[start] = endpoint.get();
        header[start + 1..start + 4].copy_from_slice(&[0.25, 0.5, 0.125].map(f32::to_bits));
        header[start + 8] = tag;
        header[start + 9..start + 12].copy_from_slice(&[0.5, 0.25, 1.].map(f32::to_bits));
        for row in header[start + 12..start + 44].chunks_exact_mut(4) {
            row[0] = 0x80010400 | 325;
            row[1..].fill(0.5f32.to_bits());
        }
        gpu.write_buffer(&snapshot, 0, &words(&header));
        let mut constants = [0u32; 24];
        constants[..4].copy_from_slice(&[1, 1, 0, 3f32.to_bits()]);
        for i in [5, 7, 10, 11, 12, 16] {
            constants[i] = 1f32.to_bits();
        }
        if left == tiny {
            constants[16] = 0.12f32.to_bits();
            constants[7] = 0.5f32.to_bits();
        }
        constants[15] = options.get();
        constants[20..].copy_from_slice(&[11, r.pool_end(), 0, mode]);
        // SAFETY: the desk owns both TLAS and the pool through completion.
        let buffers = unsafe { [left, right, gate.GetGPUVirtualAddress(), snapshot.GetGPUVirtualAddress(), r.pool()] };
        let inspect = matches!(source.get(), Emitter::Weighted { .. }) && mode & 1 != 0;
        let finish = options.get() & 8 != 0;
        let shiny_ray = (mode >> 5) == 5 && !inspect && !finish;
        let mut reads = reads;
        let pass = if finish {
            reads[5] = Some((&raw[receiver.get().1], rgba));
            &mut spatial
        } else if shiny_ray {
            let (index, f0) = receiver.get();
            let (nr, face) = &surface[index];
            reads[3] = Some((&response, rgba));
            reads[4] = Some((nr, rgba));
            reads[5] = Some((&raw[f0], rgba));
            reads[6] = Some((face, rgba));
            &mut shiny
        } else if inspect {
            &mut check
        } else if matches!(source.get(), Emitter::Weighted { .. }) {
            &mut spatial
        } else {
            &mut pass
        };
        gpu.run(|list| {
            for &(t, _) in reads.iter().flatten() {
                turn(list, t, Is::Home, Is::Read)
            }
            for &(t, _) in &writes {
                turn(list, t, Is::Home, Is::Written)
            }
            pass.run_with(device, list, &constants, &reads, &writes, &buffers, [1, 1]);
            for &(t, _) in &writes {
                turn(list, t, Is::Written, Is::Home)
            }
            for &(t, _) in reads.iter().flatten() {
                turn(list, t, Is::Read, Is::Home)
            }
        });
        let result = rays::own_buffer(device, 256).unwrap();
        gpu.copy_rows(if shiny_ray { &mirror } else { &diffuse }, &result, full, [1, 1], 256, false);
        let bytes = gpu.read_buffer(&result, 0, 16);
        std::array::from_fn::<_, 4, _>(|i| f32::from_le_bytes(bytes[i * 4..i * 4 + 4].try_into().unwrap()))
    };
    let tag = 0x80010400 | 36;
    let sun = [1., 0., 0.];
    let other_way = [-1., 0., 0.];
    assert_eq!(trace([a, b], 2, tag, 1, 0, sun), [0.; 4]);
    let lit = trace([a, b], 6, tag, 1, 0, sun);
    eprintln!("VIPT diffuse after second intersection {lit:?}");
    assert!(lit.into_iter().zip([0.25, 0.5, 0.125, -1.]).all(|(x, y)| (x - y).abs() < 0.00001));
    assert_eq!(trace([b, a], 6, tag, 1, 0, sun), lit);
    assert_eq!(trace([a, blocked], 6, tag, 1, 0, sun), [0.; 4]);
    assert_eq!(trace([a, b], 6, 0, 1, 0, sun), [0.; 4]);
    assert_eq!(trace([a, b], 6, tag, 0, 0, sun), [0.; 4]);
    assert_eq!(trace([a, b], 6, tag, 1, 1, sun), [0.; 4]);
    let direct = trace([a, b], 2, tag, 1, 0, other_way);
    assert!(direct[0] > 0.);
    assert_eq!(trace([a, b], 6, tag, 1, 0, other_way), direct);
    // An unsupported, nearer triangle blocks the continuation, even
    // when the other TLAS has a valid hit. Keep the first sun intact.
    for pair in [[unsupported, b], [b, unsupported]] {
        assert_eq!(trace(pair, 6, tag, 1, 0, sun), [0.; 4]);
        assert_eq!(trace(pair, 6, tag, 1, 0, other_way), direct);
    }
    // With normals (-1,0,0) and (1,-1,0)/sqrt(2) both terms are lit.
    // The second adds only its own radiance multiplied by the first
    // reflectance, with the same exposure of 1/4 as the direct term.
    let oblique = [-0.6, -0.8, 0.];
    let one = trace([a, tilted], 2, tag, 1, 0, oblique);
    let both = trace([a, tilted], 6, tag, 1, 0, oblique);
    eprintln!("VIPT direct {one:?} plus continuation {both:?}");
    for (i, expected) in [0.3, 1.2, 0.075].into_iter().enumerate() {
        assert!((one[i] - expected).abs() < 1e-5);
        assert!((both[i] - one[i] - lit[i] * 0.2 * std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-5);
    }
    assert_eq!(trace([a, tilted], 6, 0, 1, 0, oblique), one);

    let down = [0., 0., -1.];
    assert_eq!(trace([third, b], 6, tag, 1, 0, down), [0.; 4]);
    let three = trace([third, b], 10, tag, 1, 0, down);
    eprintln!("VIPT diffuse after third intersection {three:?}");
    assert!(three.into_iter().zip([0.25, 0.25, 0.25, -1.]).all(|(x, y)| (x - y).abs() < 1e-5));
    let up = [0., 0., 1.];
    for depth in 1..8 {
        assert_eq!(trace([left, right], 2 | ((depth - 1) << 2), tag, 1, 0, up), [0.; 4]);
    }
    let full_path = trace([left, right], 30, tag, 1, 0, up);
    eprintln!("VIPT diffuse after eighth intersection {full_path:?}");
    for (i, sun) in [8., 16., 4.].into_iter().enumerate() {
        assert!((full_path[i] - sun * 0.25 * 0.5f32.powi(8)).abs() < 1e-6);
    }
    assert_eq!(full_path[3], -1.);

    // The projected second hit is inside a different primitive at the
    // guide depth. No HDR texture is bound. Only reflectance can enter.
    assert_eq!(trace([tiny, aligned], 38, tag, 1, 0, sun), lit);
    let masked = 0x40000000 | 77;
    assert_eq!(trace([tiny, aligned], 6, masked, 1, 0, sun), [0.; 4]);
    assert_eq!(trace([tiny, behind], 38, masked, 1, 0, sun), [0.; 4]);
    let colored = trace([tiny, aligned], 38, masked, 1, 0, sun);
    eprintln!("VIPT masked albedo {colored:?}");
    for id in [34, 104, 161, 198, 257] {
        let tinted = 0x40000000 | id;
        assert_eq!(trace([tiny, aligned], 38, tinted, 1, 0, sun), colored);
        assert_eq!(trace([tiny, behind], 38, tinted, 1, 0, sun), [0.; 4]);
    }
    assert!(
        colored
            .into_iter()
            .zip([32. / 255., 256. / 255., 0.125, -1.])
            .all(|(x, y)| (x - y).abs() < 1e-5)
    );
    // The light sits on the other side of the camera. A blocker there
    // intercepts the shadow without intercepting the incident ray.
    let point = trace([a, b], 102, 0, 1, 0, sun);
    let window = (1.0f32 - 0.25 * 0.25).powi(2);
    let factor = window / ((25.01 + (0.08f32 * 2.9834).powi(2)) * std::f32::consts::PI);
    eprintln!("VIPT local test {point:?}");
    for (i, power) in [0.5, 2., 0.125].into_iter().enumerate() {
        assert!((point[i] - factor * power).abs() < 1e-5);
    }
    assert_eq!(trace([a, blocker], 102, 0, 1, 0, sun), [0.; 4]);
    source.set(Emitter::Cells(true));
    assert_eq!(trace([a, b], 102, 0, 1, 0, sun), point);
    source.set(Emitter::Cells(false));
    assert_eq!(trace([a, b], 102, 0, 1, 0, sun), [0.; 4]);
    source.set(Emitter::Retry(false));
    assert_eq!(trace([a, blocker], 102, 0, 1, 0, sun), [0.; 4]);
    source.set(Emitter::Retry(true));
    assert_eq!(trace([a, b], 102, 0, 1, 0, sun), point);
    let alternative = trace([a, blocker], 102, 0, 1, 0, sun);
    let next = (1.0f32 - 0.1225 * 0.1225).powi(2) / ((12.26 + (0.08f32 * 2.9834).powi(2)) * std::f32::consts::PI);
    for (i, power) in [0.5, 2., 0.125].into_iter().enumerate() {
        assert!((alternative[i] - next * power / 8.).abs() < 1e-5);
    }
    let mut weighted = |eye, power, frame, wall| {
        source.set(Emitter::Weighted { eye, power, frame, grid: true });
        trace([a, wall], 102, 0, 1, 0, sun)
    };
    let all = weighted(0., 1., 0, b);
    let shadowed = weighted(0., 1., 0, blocker);
    let changed = weighted(0., 0.5, 0, b);
    eprintln!("VIPT weighted all {all:?}, blocked {shadowed:?}, changed {changed:?}");
    // Full CPU enumeration, including Final Gather exposure. Neither
    // shadow nor zero room weight may transfer energy to another lamp.
    for (i, rho) in [0.25, 0.5, 0.125].into_iter().enumerate() {
        let residual = next * 1.25 * rho * 0.25;
        assert!((all[i] - point[i] - residual).abs() < 1e-5);
        assert!((shadowed[i] - residual).abs() < 1e-5);
        assert!((changed[i] - point[i] - residual * 0.6).abs() < 1e-5);
    }
    assert_eq!(weighted(-1., 1., 0, b), all);
    assert_eq!(weighted(7., 1., 0, b), all);
    assert_eq!(weighted(7., 1., 1, b), [0.; 4]);
    assert_eq!(weighted(0., 1., 0, b), all);
    // With no usable mask the full traversal must give the same weighted
    // estimate and shadow, rather than dropping the two weaker sources.
    source.set(Emitter::Weighted { eye: 0., power: 1., frame: 0, grid: false });
    assert_eq!(trace([a, b], 102, 0, 1, 0, sun), all);
    assert_eq!(trace([a, blocker], 102, 0, 1, 0, sun), shadowed);
    // Proof must compare the same pixel against the strongest lamp alone.
    // Quantization in this row is FP16. All three values are positive normals.
    let measured = trace([a, b], 171, 0, 1, 0, sun);
    assert_eq!(measured, all);
    let row = gpu.read_buffer(&snapshot, secondary::COMPARE_START, 16);
    assert_eq!(row[..4], 0x80000000u32.to_le_bytes());
    for (bytes, expected) in row[4..].chunks_exact(4).zip(point) {
        assert_eq!(bytes[..2], bytes[2..]);
        let half = u16::from_le_bytes([bytes[0], bytes[1]]);
        let value = f32::from_bits((u32::from(half) << 13) + (112 << 23));
        assert!((value - expected).abs() < 0.001 * expected, "control {value} vs {expected}");
    }
    source.set(Emitter::Tube);
    assert_eq!(trace([a, b], 102, 0, 1, 0, sun), point);
    assert_eq!(trace([blocker, a], 102, 0, 1, 0, sun), [0.; 4]);
    for mode in [Emitter::Spot(-1.), Emitter::Stale, Emitter::Missing] {
        source.set(mode);
        assert_eq!(trace([a, b], 102, 0, 1, 0, sun), [0.; 4]);
        assert_eq!(trace([a, b], 102, 0, 1, 0, other_way), direct);
    }
    for (mode, weight) in [
        (Emitter::Room(false), 0.25),
        (Emitter::Room(true), 0.75),
        (
            Emitter::Spot(1.),
            (25.01 + (0.08f32 * 2.9834).powi(2)) / (26.01 + (0.08f32 * 2.9834).powi(2)),
        ),
    ] {
        source.set(mode);
        let sample = trace([a, b], 102, 0, 1, 0, sun);
        for i in 0..3 {
            assert!((sample[i] - weight * point[i]).abs() < 1e-5);
        }
    }
    // The local term at surface two uses the first surface's throughput.
    // The secondary hit is about 6 m from the emitter. Its footprint
    // saturates the second-segment distance softening at 1.
    source.set(Emitter::Later(4.));
    assert_eq!(trace([a, b], 102, tag, 1, 0, down), [0.; 4]);
    let local_two = trace([a, b], 134, tag, 1, 0, down);
    eprintln!("VIPT local second {local_two:?}");
    let expected = (1.0f32 - 0.36 * 0.36).powi(2) / (37.01 * std::f32::consts::PI);
    for (i, power) in [0.25, 0.5, 0.125].into_iter().enumerate() {
        assert!((local_two[i] - expected * power).abs() < 3e-5);
    }
    assert_eq!(trace([b, a], 134, tag, 1, 0, down), local_two);
    assert_eq!(trace([a, blocked], 134, tag, 1, 0, down), [0.; 4]);
    assert_eq!(trace([a, b], 134, 0, 1, 0, down), [0.; 4]);
    assert_eq!(trace([a, b], 134, tag, 0, 0, down), [0.; 4]);
    source.set(Emitter::Later(0.));
    let shared = trace([a, b], 102, tag, 1, 0, down);
    assert!(shared[0] > 0.);
    assert_eq!(trace([a, b], 134, tag, 1, 0, down), shared);

    // The mirror sees the x=2 plane behind the camera. It preserves
    // distance on missing material and on an unlit or too rough hit.
    source.set(Emitter::Missing);
    let polished = trace([a, b], 166, tag, 1, 0, other_way);
    eprintln!("VIPT off-screen reflection {polished:?}");
    assert!(
        polished
            .into_iter()
            .zip([0.5, 2., 0.125, -2.9834])
            .all(|(x, y)| (x - y).abs() < 1e-5)
    );
    assert_eq!(trace([b, a], 166, tag, 1, 0, other_way), polished);
    let unlit = [0., 0., 0., -polished[3]];
    assert_eq!(trace([a, b], 166, tag, 1, 0, sun), unlit);
    assert_eq!(trace([b, blocked], 166, tag, 1, 0, other_way), [0., 0., 0., 65504.]);
    assert_eq!(trace([a, b], 166, tag, 0, 0, other_way), [0.; 4]);
    assert_eq!(trace([a, b], 166, tag, 1, 1, other_way), [0.; 4]);
    receiver.set((0, 1));
    assert_eq!(trace([a, b], 166, tag, 1, 0, other_way), unlit);
    receiver.set((1, 0));
    let brushed = trace([a, b], 166, tag, 1, 0, other_way);
    assert!(brushed.into_iter().zip(polished).all(|(x, y)| (x - y).abs() < 1e-5));
    receiver.set((2, 0));
    let wide = trace([a, b], 166, tag, 1, 0, other_way);
    assert!(wide[0] > 0. && wide[0] < polished[0] && wide[3] == polished[3]);
    receiver.set((3, 0));
    assert_eq!(trace([a, b], 166, tag, 1, 0, other_way), unlit);
    options.set(4);
    let glossy = trace([a, b], 166, tag, 1, 0, other_way);
    assert!(glossy[0] > 0. && glossy[0] < polished[0]);
    assert_eq!(glossy[3], polished[3]);
    assert_eq!(trace([a, b], 166, tag, 1, 1, other_way), [0.; 4]);
    receiver.set((0, 0));
    options.set(8);
    let vehicle = 0x10000000 | 40;
    let painted = trace([tiny, aligned], 166, vehicle, 1, 0, sun);
    assert_eq!(trace([tiny, behind], 166, vehicle, 1, 0, sun), [0.; 4]);
    receiver.set((0, 1));
    let black_f0 = trace([tiny, aligned], 166, vehicle, 1, 0, sun);
    eprintln!("VIPT broad lobe {glossy:?}, raster finish {painted:?}, zero F0 {black_f0:?}");
    assert!(painted[0] > black_f0[0] && black_f0[0] > 0.);
    assert_eq!(painted[3], -1.);
    options.set(0);
    receiver.set((0, 0));
    for id in [77, 81, 132, 198, 236, 278, 293, 331] {
        endpoint.set(0x40000000 | id);
        assert_eq!(trace([a, b], 166, tag, 1, 0, other_way), unlit);
        endpoint.set(0x60000000 | id);
        assert_eq!(trace([a, b], 166, tag, 1, 0, other_way), polished);
    }
    for bad in [0, 0x60000000 | 34, 0x60000000 | 98] {
        endpoint.set(bad);
        assert_eq!(trace([a, b], 166, tag, 1, 0, other_way), unlit);
    }
    // Reuse the valid capture and both real TLAS for a two-pixel image.
    // Pixel zero receives the unchanged off-screen sun and sees pixel
    // one's color with only the diagonal stratum. A miss still counts.
    endpoint.set(0x80010400 | 98);
    assert_eq!(trace([a, patch], 2, tag, 1, 0, other_way), direct);
    let pair = |format, data: &[u8]| {
        let target = passes::texture(device, [2, 1], format).unwrap();
        let staging = rays::own_buffer(device, 256).unwrap();
        gpu.write_buffer(&staging, 0, data);
        gpu.copy_rows(&target, &staging, format, [2, 1], 256, true);
        target
    };
    let colors = pair(full, &[0., 0., 0., 1., 0.75, 0.375, 0.1875, 1.].map(f32::to_le_bytes).concat());
    let zs = pair(DXGI_FORMAT_R32_FLOAT, &[1., 1. / 0.12].map(f32::to_le_bytes).concat());
    let nr = pair(full, &[1., 0., 0., 1., -1., 0., 0., 1.].map(f32::to_le_bytes).concat());
    let faces = pair(rgba, &[0, 255, 15, 128, 0, 0, 0, 128]);
    let read = [
        Some((&colors, full)),
        Some((&zs, DXGI_FORMAT_R32_FLOAT)),
        None,
        None,
        Some((&nr, full)),
        None,
        Some((&faces, rgba)),
    ];
    let outputs = [(); 2].map(|_| passes::texture(device, [2, 1], full).unwrap());
    let write = [(&outputs[0], full), (&outputs[1], full)];
    let mut params = [0u32; 24];
    params[..4].copy_from_slice(&[2, 1, 0, 3f32.to_bits()]);
    // Centre pixel zero on -X. Project +Z towards pixel one.
    for i in [6, 9, 12, 16] {
        params[i] = 1f32.to_bits();
    }
    params[7] = 0.14f32.to_bits();
    params[11] = 1f32.to_bits();
    params[18] = 0.5f32.to_bits();
    params[20..].copy_from_slice(&[11, r.pool_end(), 0, 2]);
    // SAFETY: the test owns these buffers until the synchronous run completes.
    let inputs = unsafe { [a, patch, gate.GetGPUVirtualAddress(), snapshot.GetGPUVirtualAddress(), r.pool()] };
    let readback = |i: usize| {
        let buf = rays::own_buffer(device, 256).unwrap();
        gpu.copy_rows(&outputs[i], &buf, full, [2, 1], 256, false);
        let b = gpu.read_buffer(&buf, 0, 16);
        std::array::from_fn::<_, 4, _>(|i| f32::from_le_bytes(b[i * 4..i * 4 + 4].try_into().unwrap()))
    };
    for shader in [
        include_bytes!(concat!(env!("OUT_DIR"), "/vipt_FOUR_TRACE.dxil")).as_slice(),
        include_bytes!(concat!(env!("OUT_DIR"), "/vipt_MIRROR_FOUR.dxil")).as_slice(),
        include_bytes!(concat!(env!("OUT_DIR"), "/vipt_WEIGHTED_FOUR.dxil")).as_slice(),
    ] {
        let mut wide = passes::Pass::with_buffers(device, shader, 24, 7, 2, [3, 2]).unwrap();
        for (flag, count) in [(0, 4.), (2, 2.), (3, 2.)] {
            params[15] = flag;
            gpu.run(|list| {
                for &(t, _) in read.iter().flatten() {
                    turn(list, t, Is::Home, Is::Read);
                }
                for &(t, _) in &write {
                    turn(list, t, Is::Home, Is::Written);
                }
                wide.run_with(device, list, &params, &read, &write, &inputs, [1, 1]);
                for &(t, _) in &write {
                    turn(list, t, Is::Written, Is::Home);
                }
                for &(t, _) in read.iter().flatten() {
                    turn(list, t, Is::Read, Is::Home);
                }
            });
            let bounced = readback(0);
            let reflected = readback(1);
            eprintln!("VIPT {count} screen samples sunlight {bounced:?} screen and distance {reflected:?}");
            assert_eq!(bounced[..3], direct[..3]);
            assert_eq!(bounced[3], -2.);
            assert_eq!(reflected[..3], [0.25 / count, 0.125 / count, 0.0625 / count]);
            assert!((reflected[3] - 2.9834).abs() < 1e-5);
        }
    }

    // Exercise the production sky miss with known clear samples and a
    // real blocker in either TLAS. No shader needs any title assets.
    let shader = concat!(
        r#"
        #define SECOND_TRACE
        RaytracingAccelerationStructure scene:register(t0,space1);
        RaytracingAccelerationStructure scene1:register(t1,space1);
        RWByteAddressBuffer snapshot:register(u0,space1);
        Texture2D<float4> surface:register(t0), normal:register(t1);
        Texture2D<float> depth:register(t2);
        static const uint SKY_DATA=32;
        cbuffer Camera:register(b0) { uint tick; };
        static const uint highTick=0;
        static const float3 right=float3(0,1,0), up=float3(0,0,1), back=float3(-1,0,0);
        static const float scaleX=1,scaleY=1;
        static const uint2 size=3;
        static const float2 jitter=0;
        "#,
        include_str!("../../shaders/vipt_sky.hlsli"),
        r#"
        [numthreads(1,1,1)] void main(){
            float3 sky=viptSkyMiss(0,normalize(float3(1,0,0.01)));
            snapshot.Store3(0,asuint(sky));
        }"#,
    );
    let code = compiled("cs_6_6", shader).unwrap();
    let mut sky = passes::Pass::with_buffers(device, &code, 1, 3, 0, [2, 1]).unwrap();
    let pixels = passes::texture(device, [3, 3], rgba).unwrap();
    let upload = rays::own_buffer(device, 768).unwrap();
    let buffer = rays::own_buffer(device, 32 + 16400).unwrap();
    let mut rgb = vec![0u32; 12];
    rgb[8..12].copy_from_slice(&[1, 7, 0, 0]);
    for _ in 0..1024 {
        rgb.extend([1., 2., 3., 0.].map(f32::to_bits));
    }
    let mut sample = |left, right, frame, blocked: u8| {
        gpu.write_buffer(&buffer, 0, &words(&rgb));
        gpu.write_buffer(&upload, 0, &[blocked; 768]);
        gpu.copy_rows(&pixels, &upload, rgba, [3, 3], 256, true);
        // SAFETY: private textures, read-only acceleration structures and
        // a UAV owned by this test through completion.
        let binds = unsafe { [left, right, buffer.GetGPUVirtualAddress()] };
        gpu.run(|list| {
            turn(list, &pixels, Is::Home, Is::Read);
            sky.run_with(device, list, &[frame], &[Some((&pixels, rgba)); 3], &[], &binds, [1, 1]);
            rays::barrier(list);
            turn(list, &pixels, Is::Read, Is::Home);
        });
        gpu.read_buffer(&buffer, 0, 12)
    };
    assert_eq!(sample(b, aligned, 7, 0), words(&[1., 2., 3.].map(f32::to_bits)));
    assert_eq!(sample(b, aligned, 6, 0), [0; 12]);
    assert_eq!(sample(b, aligned, 7, 255), [0; 12]);
    assert_eq!(sample(a, b, 7, 0), [0; 12]);
    assert_eq!(sample(b, a, 7, 0), [0; 12]);
    s.d.quiet();
}

/// Where a structure was given back a structure of instances may lie next. An instance that still names the first is left out then, and the others are
/// hit. (With it the card's builder made a structure in which nothing was hit.)
#[test]
fn an_instance_of_a_structure_of_instances_is_left_out() {
    let Some(mut s) = Scene::new() else { return };
    let plain = HIGH + 0x100;
    s.d.write(plain, &corners(0.0, 5.0).iter().flatten().map(|f| f.to_bits()).collect::<Vec<_>>());
    let own = s.geometry([0, 6], [0, 3], 0, 0, plain, 12);
    let (a, at) = s.record(4, &[own], 0);
    // SAFETY: a record of the test's.
    unsafe { s.d.rec.build(&[a], &[at], &[0]) };
    let of_instances = s.top(&[(2.0, 1, at)]);
    assert_eq!(s.hits()[1].what, 10000);
    s.top(&[(0.0, 2, of_instances), (2.0, 3, at)]);
    let got = s.hits();
    assert_eq!((got[0], got[1]), (MISS, hit(30000, 5.0, 1, 0.0)));
    // Of the very one that is built.
    let (record, to) = s.record_of(Inputs::new(TOP, 8, 2, INSTANCES), 0);
    s.top_at(record, to, &[(0.0, 4, to), (2.0, 5, at)]);
    let got = s.hits();
    assert_eq!((got[0], got[1]), (MISS, hit(50000, 5.0, 1, 0.0)));
    s.d.rec.segment();
    s.d.quiet();
}
