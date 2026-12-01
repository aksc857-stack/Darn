//! Benchmark-only mailbox serviced on the title's orbit-camera update thread.
//! The original image's build hash and both hook/setter prologues must match.
//! The worker does all filesystem work; idle hooks only inspect atomics.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::AtomicU32;
use std::cell::RefCell;
use std::time::Duration;
use darner_loader::{LoadedImage, callhook::{self, Regs}};
use windows_sys::Win32::System::{Diagnostics::Debug::ReadProcessMemory, Threading::GetCurrentProcess};
use super::{Pose, valid_name};

const CAMERA_UPDATE: usize = 0x0420_a0e0;
const CAMERA_PROLOGUE: &[u8] = &[0x41,0x57,0x41,0x56,0x41,0x55,0x41,0x54];
const PLAYER: usize = 0x0ab5_6e38;
const SET_TRANSFORM: usize = 0x0506_e300;
const SET_PROLOGUE: &[u8] = &[0x41,0x56,0x56,0x57,0x55,0x53];
const FRONTEND: usize = 0x0984_8c01;
const PAUSE: usize = 0x0abb_e2e0;
const LOOK_CALL: usize = 0x0420_a142;
const LOOK_PULL: usize = 0x00e4_e3d0;
static LOOK_AFTER: AtomicUsize = AtomicUsize::new(0);
thread_local! {
    static LOOK_STACK: RefCell<Vec<(u64,usize)>> = const { RefCell::new(Vec::new()) };
}

#[repr(C, align(16))]
struct Matrix([u32;16]);
enum Action { Capture(String), Restore(Pose,bool), Status, Release }
struct Request { id: String, action: Action }
struct Reply { id: String, result: Result<(Pose,usize),String>, save: Option<String> }
struct Restoring { id:String, pose:Pose, camera:usize, frames:u32, stable:u32, hold:bool }
struct State {
    base: usize,
    activity: fn(),
    pending: AtomicBool,
    request: Mutex<Option<Request>>,
    reply: Mutex<Option<Reply>>,
    restoring: Mutex<Option<Restoring>>,
    held: Mutex<Option<(Pose,usize)>>,
    moving: AtomicBool,
    held_ticks: AtomicU32,
    health: Mutex<Option<String>>,
}
static STATE: OnceLock<State> = OnceLock::new();

fn read<const N: usize>(address: usize) -> Result<[u8;N],String> {
    let mut bytes = [0;N];
    let mut count = 0;
    // SAFETY: ReadProcessMemory validates the source; the output has exactly N bytes.
    let ok = unsafe { ReadProcessMemory(GetCurrentProcess(), address as _,
        bytes.as_mut_ptr().cast(), N, &mut count) };
    if ok == 0 || count != N { Err("checkpoint source is not readable".into()) } else { Ok(bytes) }
}
fn pointer(address: usize) -> Result<usize,String> { Ok(u64::from_le_bytes(read(address)?) as usize) }
fn camera_angles(camera: usize) -> Result<[f32;2],String> {
    let bytes = read::<8>(camera+0x1c88)?;
    let angles = [f32::from_le_bytes(bytes[..4].try_into().expect("four bytes")),
        f32::from_le_bytes(bytes[4..].try_into().expect("four bytes"))];
    if angles.iter().any(|v| !v.is_finite()) || angles[0].abs()>100.0 || angles[1].abs()>std::f32::consts::PI {
        return Err("camera angles are outside the supported range".into());
    }
    Ok(angles)
}
fn angle_delta(target:f32,current:f32) -> f32 {
    (target-current+std::f32::consts::PI).rem_euclid(std::f32::consts::TAU)-std::f32::consts::PI
}

fn perform(state: &State, camera: usize, action: &Action) -> Result<(Pose,usize),String> {
    if read::<1>(state.base+FRONTEND)?[0] != 0 || read::<2>(state.base+PAUSE)? != [0,0] {
        return Err("title is in a menu or paused".into());
    }
    let player = pointer(state.base+PLAYER)?;
    if player < 0x10000 || read::<1>(player+0x30)?[0] != 3 {
        return Err("no live player pedestrian".into());
    }
    let vtable = pointer(player)?;
    if pointer(vtable+0x170)? != state.base+SET_TRANSFORM {
        return Err("player transform setter does not match this build".into());
    }
    let bytes = read::<64>(player+0x40)?;
    let mut matrix = Matrix(std::array::from_fn(|i|
        u32::from_le_bytes(bytes[i*4..i*4+4].try_into().expect("four-byte chunk"))));
    Pose::from_matrix(&matrix.0)?;
    if let Action::Restore(pose,_) = action {
        pose.apply_to(&mut matrix.0)?;
        type Setter = unsafe extern "system" fn(usize,*const Matrix,u8,u8,u8);
        // SAFETY: exact known build, checked prologue/vtable, aligned validated
        // matrix and live local player; invoked from the title's camera update.
        unsafe {
            let setter: Setter = std::mem::transmute(state.base+SET_TRANSFORM);
            setter(player, &matrix, 1, 1, 1);
        }
    }
    let mut pose = Pose::from_matrix(&matrix.0)?;
    pose.camera = Some(camera_angles(camera)?);
    Ok((pose,camera))
}

unsafe extern "C" fn before_look(regs: *mut Regs) {
    let Some(state) = STATE.get() else { return };
    if !state.moving.load(Ordering::Acquire) { return; }
    // SAFETY: callhook passes a live register block for the verified orbit look call.
    let regs = unsafe { &mut *regs };
    LOOK_STACK.with(|s|s.borrow_mut().push((regs.ret,regs.rcx as usize)));
    regs.ret = LOOK_AFTER.load(Ordering::Relaxed) as u64;
}

unsafe extern "C" fn after_look(_rax:u64,slot:*mut u64) {
    let Some((ret,block)) = LOOK_STACK.with(|s|s.borrow_mut().pop()) else { std::process::abort() };
    // SAFETY: after_stub supplies the return slot belonging to this intercepted call.
    unsafe { *slot = ret; }
    let Some(state) = STATE.get() else { return };
    let active = state.restoring.lock().unwrap_or_else(|e|e.into_inner()).as_ref()
        .map(|goal|(goal.pose.camera,goal.camera));
    let active = active.or_else(||state.held.lock().unwrap_or_else(|e|e.into_inner()).as_ref()
        .map(|(pose,camera)|(pose.camera,*camera)));
    let Some((Some(wanted),camera)) = active else { return };
    if block != camera+0xa70 { return; }
    let Ok(current) = camera_angles(camera) else { return };
    let delta = [angle_delta(wanted[0],current[0]).clamp(-0.4,0.4),
        (wanted[1]-current[1]).clamp(-0.3,0.3)];
    // SAFETY: this is the live LookInputBlock just populated by the title.
    // We supply radian input deltas through its normal camera input path.
    unsafe { (block as *mut [f32;2]).write_unaligned(delta); }
}

fn advance_restore(state:&State,camera:usize) {
    let mut guard = state.restoring.lock().unwrap_or_else(|e|e.into_inner());
    let Some(goal) = guard.as_mut() else { return };
    let actual = perform(state,camera,&Action::Status);
    goal.frames += 1;
    let close = actual.as_ref().is_ok_and(|(pose,_)| {
        pose.position.iter().zip(goal.pose.position).all(|(a,b)|(a-b).abs()<0.02)
            && goal.pose.camera.is_none_or(|wanted|pose.camera.is_some_and(|now|
                angle_delta(wanted[0],now[0]).abs()<0.003 && (wanted[1]-now[1]).abs()<0.003))
    });
    goal.stable = if close {goal.stable+1} else {0};
    let settled = goal.stable >= if goal.hold {120} else {6};
    if settled || goal.frames >= 300 || camera != goal.camera {
        let hold = settled && goal.hold;
        if hold {
            *state.held.lock().unwrap_or_else(|e|e.into_inner()) = Some((goal.pose.clone(),camera));
            *state.health.lock().unwrap_or_else(|e|e.into_inner()) = Some("held".into());
        }
        let result = if settled {actual} else {
            Err(format!("checkpoint did not settle after {} frames: {:?}",goal.frames,actual))
        };
        *state.reply.lock().unwrap_or_else(|e|e.into_inner()) = Some(Reply {
            id:goal.id.clone(),result,save:None,
        });
        *guard = None;
        state.moving.store(hold,Ordering::Release);
    }
}

fn check_held_view(state:&State,camera:usize) {
    if !state.held_ticks.fetch_add(1,Ordering::Relaxed).is_multiple_of(30) { return; }
    let mut guard = state.held.lock().unwrap_or_else(|e|e.into_inner());
    let Some((wanted,expected_camera)) = guard.as_ref() else { return };
    let actual = perform(state,camera,&Action::Status);
    let intact = camera == *expected_camera && actual.as_ref().is_ok_and(|(pose,_)|
        pose.position.iter().zip(wanted.position).all(|(a,b)|(a-b).abs()<0.05)
            && wanted.camera.is_none_or(|a|pose.camera.is_some_and(|b|
                angle_delta(a[0],b[0]).abs()<0.02 && (a[1]-b[1]).abs()<0.02)));
    if !intact {
        *state.health.lock().unwrap_or_else(|e|e.into_inner()) = Some(format!("lost checkpoint view: {actual:?}"));
        *guard = None;
        state.moving.store(false,Ordering::Release);
    }
}

unsafe extern "C" fn before_camera(regs: *mut Regs) {
    let Some(state) = STATE.get() else { return };
    // SAFETY: verified camera entry gives a live camera instance in RCX.
    let camera = unsafe { (*regs).rcx as usize };
    if state.moving.load(Ordering::Acquire) {
        advance_restore(state,camera);
        check_held_view(state,camera);
    }
    if !state.pending.load(Ordering::Acquire) { return; }
    let Ok(mut guard) = state.request.try_lock() else { return };
    let Some(request) = guard.take() else { return };
    state.pending.store(false,Ordering::Release);
    drop(guard);
    if matches!(request.action,Action::Restore(..)|Action::Release) {
        *state.held.lock().unwrap_or_else(|e|e.into_inner()) = None;
        state.moving.store(false,Ordering::Release);
        *state.health.lock().unwrap_or_else(|e|e.into_inner()) = Some("released".into());
    }
    let result = std::panic::catch_unwind(|| perform(state,camera,&request.action))
        .unwrap_or_else(|_| Err("checkpoint hook panicked".into()));
    if result.is_ok() && let Action::Restore(pose,hold) = &request.action {
        *state.restoring.lock().unwrap_or_else(|e|e.into_inner()) = Some(Restoring {
            id:request.id,pose:pose.clone(),camera,frames:0,stable:0,hold:*hold,
        });
        state.moving.store(true,Ordering::Release);
        return;
    }
    let save = match request.action { Action::Capture(name) => Some(name), _ => None };
    *state.reply.lock().unwrap_or_else(|e|e.into_inner()) = Some(Reply { id:request.id,result,save });
}

fn request(text: &str, root: &Path, build: &str) -> Result<Request,String> {
    if text.len() > 256 { return Err("checkpoint command is too long".into()); }
    let args: Vec<_> = text.split_whitespace().collect();
    if args.len() < 2 || !valid_name(args[0]) { return Err("expected: id capture|restore name, or id status".into()); }
    let action = match args.as_slice() {
        [_,"status"] => Action::Status,
        [_,"release"] => Action::Release,
        [_,"capture",name] if valid_name(name) => {
            if root.join(format!("{name}.pose")).exists() { return Err("checkpoint already exists; choose a new name".into()); }
            Action::Capture((*name).into())
        }
        [_,verb @ ("restore"|"hold"),name] if valid_name(name) => {
            let path = root.join(format!("{name}.pose"));
            if std::fs::metadata(&path).map_err(|e|e.to_string())?.len() > 4096 { return Err("checkpoint is too large".into()); }
            let text = std::fs::read_to_string(path).map_err(|e|e.to_string())?;
            let pose = Pose::decode(&text,build)?;
            if *verb == "hold" && pose.camera.is_none() { return Err("holding a view requires a checkpoint with camera angles".into()); }
            Action::Restore(pose,*verb == "hold")
        }
        _ => return Err("invalid checkpoint command".into()),
    };
    Ok(Request { id:args[0].into(),action })
}

fn publish(root: &Path, line: &str) {
    if let Err(error) = std::fs::write(root.join("response.txt"),line) {
        tracing::warn!(%error,"checkpoint response could not be written");
    }
    if let Ok(mut log) = std::fs::OpenOptions::new().create(true).append(true).open(root.join("responses.log")) {
        let _ = writeln!(log,"{line}");
    }
}

fn worker(root: PathBuf, build: &'static str) {
    let state = STATE.get().expect("initialized checkpoint state");
    // Ignore a stale command from a previous process. The controller issues
    // a fresh ID after this process reports readiness.
    let mut last = std::fs::read_to_string(root.join("command.txt")).unwrap_or_default();
    publish(&root,&format!("ready pid={}",std::process::id()));
    let mut busy = false;
    let mut last_activity = std::time::Instant::now();
    loop {
        if last_activity.elapsed() >= Duration::from_secs(3)
            && state.held.lock().unwrap_or_else(|e|e.into_inner()).is_some()
        {
            // The idle cinematic uses another camera while continuing to
            // update the orbit rig. Real synthetic pad activity prevents it;
            // changing LookInputBlock activity flags alone did not (run 05).
            (state.activity)();
            last_activity = std::time::Instant::now();
        }
        let health = state.health.lock().unwrap_or_else(|e|e.into_inner()).take();
        if let Some(health) = health
            && let Err(error) = std::fs::write(root.join("health.txt"),health)
        { tracing::warn!(%error,"checkpoint health could not be written"); }
        let reply = state.reply.lock().unwrap_or_else(|e|e.into_inner()).take();
        if let Some(reply) = reply {
            let result = reply.result.and_then(|(pose,camera)| {
                if let Some(name) = reply.save {
                    let path = root.join(format!("{name}.pose"));
                    darner_core::ensure_outside_repo(&path).map_err(|e|e.to_string())?;
                    let mut file = std::fs::OpenOptions::new().write(true).create_new(true)
                        .open(path).map_err(|e|e.to_string())?;
                    file.write_all(pose.encode(build).as_bytes()).map_err(|e|e.to_string())?;
                    file.sync_all().map_err(|e|e.to_string())?;
                }
                Ok(format!("{} ok position={:?} angles={:?} camera={camera:#x}",reply.id,pose.position,pose.camera))
            });
            publish(&root,&result.unwrap_or_else(|e|format!("{} error {e}",reply.id)));
            busy = false;
        }
        if !busy && std::fs::metadata(root.join("command.txt")).is_ok_and(|m|m.len() <= 256)
            && let Ok(text) = std::fs::read_to_string(root.join("command.txt"))
            && text != last
        {
            last = text.clone();
            match request(&text,&root,build) {
                Ok(request) => {
                    *state.request.lock().unwrap_or_else(|e|e.into_inner()) = Some(request);
                    state.pending.store(true,Ordering::Release);
                    busy = true;
                }
                Err(error) => publish(&root,&format!("{} error {error}",text.split_whitespace().next().unwrap_or("invalid"))),
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Installs only when DARNER_CHECKPOINT_DIR is set, before any title thread runs.
/// # Safety
/// `image` must stay mapped for the process lifetime and no title code may run yet.
pub unsafe fn install(image: &LoadedImage, build: Option<&'static crate::KnownBuild>, activity:fn()) -> Result<(),String> {
    let Some(root) = std::env::var_os("DARNER_CHECKPOINT_DIR") else { return Ok(()) };
    let build = build.filter(|b|b.blake3 == crate::KNOWN_BUILDS[0].blake3)
        .ok_or("checkpoint hook requires the verified title build")?;
    let root = PathBuf::from(root);
    darner_core::ensure_outside_repo(&root).map_err(|e|e.to_string())?;
    std::fs::create_dir_all(&root).map_err(|e|e.to_string())?;
    let root = std::fs::canonicalize(root).map_err(|e|e.to_string())?;
    if read::<6>(image.base()+SET_TRANSFORM)? != SET_PROLOGUE { return Err("checkpoint setter signature differs".into()); }
    STATE.set(State {base:image.base(),activity,pending:AtomicBool::new(false),
        request:Mutex::new(None),reply:Mutex::new(None),restoring:Mutex::new(None),held:Mutex::new(None),
        moving:AtomicBool::new(false),held_ticks:AtomicU32::new(0),health:Mutex::new(None)})
        .map_err(|_|"checkpoint hook already initialized")?;
    LOOK_AFTER.store(callhook::after_stub(after_look).map_err(|e|e.to_string())?,Ordering::Relaxed);
    // SAFETY: pre-start installation; redirect_call verifies the original call target.
    unsafe { callhook::redirect_call(image.base()+LOOK_CALL,image.base()+LOOK_PULL,before_look) }
        .map_err(|e|e.to_string())?;
    // SAFETY: caller guarantees pre-start installation; hook_entry validates its signature.
    unsafe { callhook::hook_entry(image.base()+CAMERA_UPDATE,CAMERA_PROLOGUE,before_camera) }
        .map_err(|e|e.to_string())?;
    std::thread::Builder::new().name("darner-checkpoint".into())
        .spawn(move ||worker(root,build.blake3)).map_err(|e|e.to_string())?;
    tracing::info!("benchmark pose checkpoint hook installed (capture/restore/status mailbox)");
    Ok(())
}
