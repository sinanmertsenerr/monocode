//! Launch only a verified Blender bundle, with a fresh private home, an
//! immutable input copy and one bounded output file. No shell or PATH lookup.
use super::{Clip, Job, raster};
use std::{
    ffi::OsStr,
    fs::{self, File},
    io::{BufReader, Read, Write},
    os::{
        fd::AsRawFd,
        unix::{
            ffi::OsStrExt,
            fs::{FileExt, OpenOptionsExt},
            process::ExitStatusExt,
        },
    },
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    time::Duration,
};

const FAILED: &str = "Blender sahneyi güvenli modda açamadı.";
const NO_BLENDER: &str = "Blender Foundation imzalı uygun bir Blender kurulumu bulunamadı.";
const PROTECTION: &str = "Blender için güvenli çalışma ortamı kurulamadı.";
const MISSING: &str = "Blender dosyası okunamadı.";
const INVALID: &str = "Geçerli bir .blend dosyası gerekli.";
const LIMIT: &str = "Blender önizlemesi için dosya en fazla 32 MiB olabilir.";
const MAX_INPUT: u64 = 32 << 20;
const SANDBOX: &str = "/usr/bin/sandbox-exec";
const REQUIREMENT: &str = r#"-R=identifier "org.blenderfoundation.blender" and anchor apple generic and certificate 1[field.1.2.840.113635.100.6.2.6] exists and certificate leaf[field.1.2.840.113635.100.6.1.13] exists and certificate leaf[subject.OU] = "68UA947AUU""#;

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Result<Self, &'static str> {
        let mut path = *b"/private/tmp/monocode-blender.XXXXXXXXXXXX\0";
        // SAFETY: mkdtemp mutates a writable NUL-terminated template in place
        // and atomically creates a mode-0700 directory without following links.
        if unsafe { libc::mkdtemp(path.as_mut_ptr().cast()) }.is_null() {
            return Err(PROTECTION);
        }
        Ok(Self(OsStr::from_bytes(&path[..path.len() - 1]).into()))
    }

    fn file(&self, name: &str) -> Result<File, &'static str> {
        File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(self.0.join(name))
            .map_err(|_| PROTECTION)
    }

    fn stage(&self, path: &Path, job: &Job) -> Result<(), &'static str> {
        if !path.is_absolute()
            || !path.extension().is_some_and(|ext| {
                ["blend", "blend1", "blend2"]
                    .iter()
                    .any(|e| ext.eq_ignore_ascii_case(e))
            })
        {
            return Err(INVALID);
        }
        // The caller supplied a scope-resolved path. Do not follow replacement
        // symlinks in any component, or wait for a writer on a named pipe.
        let mut input = File::options()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW_ANY | libc::O_NONBLOCK)
            .open(path)
            .map_err(|_| MISSING)?;
        let meta = input.metadata().map_err(|_| MISSING)?;
        if !meta.is_file() || meta.len() < 12 {
            return Err(INVALID);
        }
        if meta.len() > MAX_INPUT {
            return Err(LIMIT);
        }
        let mut copy = self.file("input.blend")?;
        let mut buffer = vec![0; 128 << 10];
        let mut copied = 0u64;
        loop {
            job.check()?;
            let n = input.read(&mut buffer).map_err(|_| MISSING)?;
            if n == 0 {
                break;
            }
            let chunk = &buffer[..n];
            if copied == 0
                && !chunk.starts_with(b"BLENDER")
                && !chunk.starts_with(&[0x1f, 0x8b])
                && !chunk.starts_with(&[0x28, 0xb5, 0x2f, 0xfd])
            {
                return Err(INVALID);
            }
            copied += n as u64;
            if copied > MAX_INPUT {
                return Err(LIMIT);
            }
            copy.write_all(chunk).map_err(|_| PROTECTION)?;
        }
        if copied != meta.len() {
            return Err(MISSING);
        }
        Ok(())
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn command(program: &str) -> Command {
    let mut cmd = Command::new(program);
    cmd.env_clear()
        .env("PATH", "/usr/bin:/bin")
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd
}

struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        // Also covers cancellation, timeouts and errors while polling. The
        // sandbox denies process-fork, so the worker cannot leave descendants.
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn resident_bytes(child: &Child) -> std::io::Result<u64> {
    let mut info = std::mem::MaybeUninit::<libc::proc_taskinfo>::uninit();
    let len = size_of::<libc::proc_taskinfo>() as i32;
    // SAFETY: PROC_PIDTASKINFO writes proc_taskinfo, read only on full success.
    unsafe {
        let n = libc::proc_pidinfo(
            child.id() as i32,
            libc::PROC_PIDTASKINFO,
            0,
            info.as_mut_ptr().cast(),
            len,
        );
        if n != len {
            return Err(std::io::Error::last_os_error());
        }
        Ok(info.assume_init().pti_resident_size)
    }
}

fn run(
    cmd: &mut Command,
    job: &Job,
    mut tick: impl FnMut(),
) -> Result<(ExitStatus, Vec<u8>), &'static str> {
    job.check()?;
    let monitor = cmd.get_program() == SANDBOX;
    let mut exiting = false;
    let mut child = Running(cmd.spawn().map_err(|_| PROTECTION)?);
    // Drain Spotlight while running. Waiting for exit before consuming a full
    // pipe would stall both discovery and cancellation on many matches.
    let mut data = Vec::new();
    if let Some(pipe) = &child.0.stdout {
        // SAFETY: this is our own live, read-only pipe descriptor.
        if unsafe { libc::fcntl(pipe.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) } < 0 {
            return Err(PROTECTION);
        }
    }
    loop {
        job.check()?;
        let status = child.0.try_wait().map_err(|_| PROTECTION)?;
        if let Some(pipe) = &mut child.0.stdout {
            let room = (32 << 10) - data.len();
            if let Err(e) = pipe.take(room as u64).read_to_end(&mut data)
                && e.kind() != std::io::ErrorKind::WouldBlock
            {
                return Err(NO_BLENDER);
            }
            if data.len() == 32 << 10 {
                return Err(NO_BLENDER);
            }
        }
        if let Some(status) = status {
            return Ok((status, data));
        }
        // Darwin's RLIMIT_AS does not provide a hard address-space ceiling.
        if monitor {
            match resident_bytes(&child.0) {
                Ok(bytes) if bytes > 1024 << 20 => return Err(raster::LARGE),
                Ok(_) => exiting = false,
                // An exiting Darwin task disappears from proc_pidinfo just
                // before waitpid can reap it. Allow one poll for its status,
                // never accept a live process with unavailable accounting.
                Err(e) if !exiting && e.raw_os_error() == Some(libc::ESRCH) => exiting = true,
                Err(_) => return Err(PROTECTION),
            }
        }
        tick();
        job.check()?;
        std::thread::sleep(Duration::from_millis(15));
    }
}

fn verified(path: &Path, job: &Job) -> Result<Option<PathBuf>, &'static str> {
    if !path.is_absolute() || path.extension() != Some(OsStr::new("app")) {
        return Ok(None);
    }
    let Ok(bundle) = path.canonicalize() else {
        return Ok(None);
    };
    let exe = bundle.join("Contents/MacOS/Blender");
    if !exe.is_file() || exe.canonicalize().as_ref().ok() != Some(&exe) {
        return Ok(None);
    }
    // Verify signed resources (including bundled Python) as well as the
    // designated Developer ID. Spotlight metadata alone grants no trust.
    let (status, _) = run(
        command("/usr/bin/codesign")
            .args(["--verify", "--strict", "--deep", REQUIREMENT])
            .arg(&bundle),
        job,
        || {},
    )?;
    Ok(status.success().then_some(bundle))
}

fn discover(job: &Job) -> Result<PathBuf, &'static str> {
    if !Path::new(SANDBOX).is_file() {
        return Err(PROTECTION);
    }
    let default = Path::new("/Applications/Blender.app");
    if let Some(bundle) = verified(default, job)? {
        return Ok(bundle);
    }
    let (status, data) = run(
        command("/usr/bin/mdfind")
            .args([
                "-0",
                r#"kMDItemCFBundleIdentifier == "org.blenderfoundation.blender""#,
            ])
            .stdout(Stdio::piped()),
        job,
        || {},
    )?;
    if status.success() {
        for name in data.split(|&b| b == 0).take(16) {
            let path = Path::new(OsStr::from_bytes(name));
            if path != default
                && let Some(bundle) = verified(path, job)?
            {
                return Ok(bundle);
            }
        }
    }
    Err(NO_BLENDER)
}

const PROFILE: &str = include_str!("preview.sb");

fn sandbox(bundle: &Path, dir: &Path, profile: &str) -> Command {
    let exe = bundle.join("Contents/MacOS/Blender");
    let mut cmd = command(SANDBOX);
    cmd.current_dir(dir)
        .env("HOME", dir)
        .env("TMPDIR", dir)
        .env("BLENDER_USER_RESOURCES", dir)
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .env("OPENBLAS_NUM_THREADS", "1")
        .env("OMP_NUM_THREADS", "1")
        .env("VECLIB_MAXIMUM_THREADS", "1")
        .args([
            "-D",
            &format!("EXE={}", exe.display()),
            "-D",
            &format!("APP={}", bundle.display()),
            "-D",
            &format!("WORK={}", dir.display()),
            "-D",
            &format!("OUTPUT={}/triangles", dir.display()),
            "-p",
            profile,
        ])
        .arg(exe)
        .args([
            "--background",
            "--factory-startup",
            "--disable-autoexec",
            "--offline-mode",
            "--disable-depsgraph-on-file-load",
            "--disable-crash-handler",
            "--disable-abort-handler",
            "--threads",
            "2",
            "--python-exit-code",
            "22",
            "--python-expr",
        ]);
    cmd
}

pub(super) fn sample(
    path: &Path,
    job: &Job,
    progress: impl Fn(usize, usize),
) -> Result<Clip, &'static str> {
    let work = Scratch::new()?;
    work.stage(path, job)?;
    let output = work.file("triangles")?;
    let bundle = discover(job)?;
    // The child publishes progress in the reserved header while sampling.
    // Only the final, validated MCB1 stream is ever decoded.
    let mut reported = None;
    let (status, _) = run(
        sandbox(&bundle, &work.0, PROFILE).arg(include_str!("scene.py")),
        job,
        || {
            let mut header = [0; 6];
            if output.read_at(&mut header, 0).ok() == Some(6) && &header[..4] == b"WORK" {
                let (done, total) = (header[4] as usize, header[5] as usize);
                if (2..=60).contains(&total) && done < total {
                    if reported.is_none() {
                        progress(0, total);
                        reported = Some(0);
                    }
                    if Some(done) > reported {
                        progress(done, total);
                        reported = Some(done);
                    }
                }
            }
        },
    )?;
    match status.code() {
        Some(0) => {}
        Some(1 | 20) => return Err(PROTECTION),
        Some(21) => return Err(raster::LARGE),
        Some(23) => return Err("Bağlı Blender kütüphaneleri güvenli önizlemede açılamaz."),
        Some(24) => return Err(raster::STILL),
        Some(25) => return Err("Bu sahnede önizlenebilir geometri yok."),
        _ if matches!(status.signal(), Some(libc::SIGXCPU | libc::SIGXFSZ)) => {
            return Err(raster::LARGE);
        }
        _ => return Err(FAILED),
    }
    raster::decode(BufReader::new(output), job, |i, n| {
        if Some(i) > reported {
            progress(i, n);
        }
    })
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
