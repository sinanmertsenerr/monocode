use super::super::render;
use super::*;
use std::{
    cell::RefCell,
    os::unix::fs::symlink,
    sync::atomic::{AtomicBool, Ordering},
    time::Instant,
};

fn job(cancel: &AtomicBool) -> Job<'_> {
    Job {
        cancel,
        start: Instant::now(),
    }
}

#[test]
fn cancellation_does_not_open_or_launch_anything() {
    let result = render(
        Path::new("absent.blend"),
        &AtomicBool::new(true),
        |_, _| panic!(),
    );
    assert!(result.err().unwrap().contains("iptal"));
}

#[test]
fn invalid_oversize_and_symlink_inputs_fail_before_discovery() {
    let dir = Scratch::new().unwrap();
    let input = dir.0.join("source.blend");
    let link = dir.0.join("link.blend");
    fs::write(&input, b"not a blender file").unwrap();
    symlink(&input, &link).unwrap();
    let attempt = |p: &Path| {
        render(p, &AtomicBool::new(false), |_, _| panic!())
            .err()
            .unwrap()
    };
    assert_eq!(attempt(&input), INVALID);
    fs::write(&input, b"BLENDER-v500").unwrap();
    assert_eq!(attempt(&link), MISSING);
    File::options()
        .write(true)
        .open(&input)
        .unwrap()
        .set_len((32 << 20) + 1)
        .unwrap();
    assert_eq!(attempt(&input), LIMIT);
}

#[test]
fn an_unsigned_bundle_with_the_expected_name_is_never_selected() {
    let dir = Scratch::new().unwrap();
    let bundle = dir.0.join("Blender.app");
    let mac = bundle.join("Contents/MacOS");
    fs::create_dir_all(&mac).unwrap();
    fs::write(mac.join("Blender"), b"not an application").unwrap();
    assert!(
        verified(&bundle, &job(&AtomicBool::new(false)))
            .unwrap()
            .is_none()
    );
}

#[test]
fn failed_jobs_remove_the_copy_and_partial_output() {
    let dir = Scratch::new().unwrap();
    let path = dir.0.clone();
    dir.file("input.blend").unwrap();
    dir.file("triangles").unwrap();
    let expired = Job {
        cancel: &AtomicBool::new(false),
        start: Instant::now() - Duration::from_secs(46),
    };
    assert!(run(&mut command("/usr/bin/true"), &expired, || panic!()).is_err());
    drop(dir);
    assert!(!path.exists());
}

#[test]
#[ignore = "requires signed Blender and sandbox-exec"]
fn sandbox_blocks_external_io_network_exec_and_cancels_a_live_worker() {
    let cancel = AtomicBool::new(false);
    let job = job(&cancel);
    let bundle = discover(&job).unwrap();
    let outside = Scratch::new().unwrap();
    let sentinel = outside.0.join("sentinel");
    fs::write(&sentinel, b"unchanged").unwrap();
    let work = Scratch::new().unwrap();
    symlink(&sentinel, work.0.join("escape")).unwrap();
    work.file("input.blend").unwrap();
    let output = work.file("triangles").unwrap();
    let probe = r#"
import bpy, os, socket, subprocess, time
def blocked(action):
    try:
        action()
    except PermissionError:
        return
    raise RuntimeError("sandbox operation allowed")
if bpy.app.online_access or bpy.context.preferences.filepaths.use_scripts_auto_execute:
    raise RuntimeError("Blender protection disabled")
blocked(lambda: open("escape", "rb"))
blocked(lambda: open("escape", "wb"))
blocked(lambda: open("input.blend", "r+b"))
blocked(lambda: open("another", "xb"))
blocked(lambda: subprocess.run(["/usr/bin/true"]))
with socket.socket() as s:
    blocked(lambda: s.connect(("127.0.0.1", 9)))
with open("triangles", "r+b") as f:
    f.write(b"ok")
time.sleep(10)
"#;
    let mut started = None;
    let result = run(sandbox(&bundle, &work.0, PROFILE).arg(probe), &job, || {
        if output.metadata().unwrap().len() == 2 {
            started = Some(Instant::now());
            cancel.store(true, Ordering::Release);
        }
    });
    assert!(result.unwrap_err().contains("iptal"));
    let elapsed = started.unwrap().elapsed();
    eprintln!("Live Blender cancellation and reap: {elapsed:?}");
    assert!(elapsed < Duration::from_secs(2));
    assert_eq!(fs::read(sentinel).unwrap(), b"unchanged");
}

// Only this trusted fixture generator can create files in its otherwise
// empty home. Render below always uses a fresh copy and the production rules.
#[test]
#[ignore = "requires signed Blender and sandbox-exec"]
fn real_blender_motion_camera_scripts_and_static_scene() {
    let work = Scratch::new().unwrap();
    let cancel = AtomicBool::new(false);
    let setup = job(&cancel);
    let bundle = discover(&setup).unwrap();
    let fixture_profile = format!("{PROFILE}\n(allow file-write* (subpath (param \"WORK\")))");
    let generator = r#"
import bpy, os
s = bpy.context.scene
cube = bpy.data.objects["Cube"]
def save(name):
    s.frame_set(s.frame_start)
    bpy.ops.wm.save_as_mainfile(filepath=os.path.abspath(name+".blend"), compress=True)
s.frame_end = 12
save("static")
s.render.resolution_x, s.render.resolution_y = 720, 1280
s.render.fps, s.render.fps_base = 50, 2
s.frame_start, s.frame_end = 13, 262
for frame, x in [(13, 6), (262, 8)]:
    s.camera.location.x = x
    s.camera.keyframe_insert(data_path="location",frame=frame)
save("camera")
s.camera = None
s.render.resolution_x, s.render.resolution_y = 1280, 720
s.render.fps, s.render.fps_base = 24, 1
s.frame_start, s.frame_end = 1, 48
for frame, x in [(1, -4), (48, 4)]:
    cube.location.x = x
    cube.keyframe_insert(data_path="location",frame=frame)
text = bpy.data.texts.new("do_not_run.py")
text.write("import bpy\nbpy.context.scene.frame_end = 1\n")
text.use_module = True
save("motion")
"#;
    let (status, _) = run(
        sandbox(&bundle, &work.0, &fixture_profile).arg(generator),
        &setup,
        || {},
    )
    .unwrap();
    assert!(status.success());

    let still = render(&work.0.join("static.blend"), &cancel, |_, _| {});
    assert_eq!(still.err(), Some(raster::STILL));

    let camera = render(&work.0.join("camera.blend"), &cancel, |_, _| {}).unwrap();
    assert!((2..=60).contains(&camera.frames.len()));
    assert!(camera.frames.first() != camera.frames.last());
    assert_eq!(
        camera.times.iter().sum::<Duration>(),
        Duration::from_secs(10)
    );
    assert!(camera.frames[0].height() > camera.frames[0].width());
    drop(camera);

    let path = work.0.join("motion.blend");
    let before = fs::read(&path).unwrap();
    let steps = RefCell::new(Vec::new());
    let clip = render(&path, &cancel, |i, n| steps.borrow_mut().push((i, n))).unwrap();
    let n = clip.frames.len();
    assert_eq!(
        n, 48,
        "a registered text block must not change the timeline"
    );
    assert_eq!(clip.times.len(), n);
    assert_eq!(clip.times.iter().sum::<Duration>(), Duration::from_secs(2));
    assert!(clip.times.iter().all(|d| !d.is_zero()));
    assert!(
        clip.frames
            .iter()
            .map(|im| im.as_raw().len())
            .sum::<usize>()
            <= 24 << 20
    );
    assert!(clip.frames.windows(2).filter(|p| p[0] != p[1]).count() >= 40);
    let center = |frame: &image::RgbaImage| {
        let mut x_sum = 0;
        let mut count = 0;
        for (x, _, pix) in frame.enumerate_pixels() {
            if pix[0] > 100 {
                x_sum += x;
                count += 1;
            }
        }
        assert!(count > 100);
        x_sum as f32 / count as f32 / frame.width() as f32
    };
    assert!(center(&clip.frames[0]) < 0.4);
    assert!(center(&clip.frames[n - 1]) > 0.6);
    let steps = steps.into_inner();
    assert_eq!(steps.first(), Some(&(0, n)));
    assert_eq!(steps.last(), Some(&(n, n)));
    assert!(steps.windows(2).all(|a| a[0].0 < a[1].0));
    assert!(steps.iter().all(|&(i, total)| total == n && i <= n));
    assert_eq!(before, fs::read(&path).unwrap());
}
