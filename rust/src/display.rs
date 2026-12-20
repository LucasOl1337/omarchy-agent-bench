//! Allocation runs under the shared .display-lock, including Xvnc startup.
use serde::Serialize;
use std::fs::{self, Metadata, OpenOptions};
use std::io::{self, Read};
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
use std::path::Path;
use std::process::Child;
use std::time::{Duration, Instant};

const RANGE: std::ops::Range<u16> = 80..200;

#[derive(Debug, Default, Serialize)]
pub struct Capacity {
    pub total: usize,
    pub free: usize,
    pub reclaimable: usize,
    #[serde(skip)]
    first: Option<u16>,
}

impl Capacity {
    pub fn exhausted(&self) -> bool {
        self.free == 0 && self.reclaimable == 0
    }
}

pub fn capacity() -> Capacity {
    scan(Path::new("/tmp"), false)
}

// Called under .display-lock. Sweep the full range so stale high-numbered
// slots from a crash or an older service are not left behind indefinitely.
pub fn allocate() -> Option<String> {
    scan(Path::new("/tmp"), true).first.map(|n| format!(":{n}"))
}

fn scan(tmp: &Path, recover: bool) -> Capacity {
    let mut result = Capacity {
        total: RANGE.len(),
        ..Default::default()
    };
    let mut sockets = None;
    for n in RANGE {
        let lock = tmp.join(format!(".X{n}-lock"));
        let sock = tmp.join(format!(".X11-unix/X{n}"));
        if absent(&lock) && absent(&sock) {
            result.free += 1;
        } else if reclaim(&lock, &sock, &mut sockets, recover) {
            result.reclaimable += 1;
        } else {
            continue;
        }
        result.first.get_or_insert(n);
    }
    result
}

pub fn full_message(name: &str) -> String {
    format!(
        "Sem display livre para a bancada {name}. Consulte agent-bench doctor {name} (display_slots). Aguarde uma vaga e repita agent-bench ensure {name} com o mesmo nome. Não apague arquivos de tela nem pare bancadas alheias."
    )
}

fn absent(path: &Path) -> bool {
    matches!(path.symlink_metadata(), Err(e) if e.kind() == io::ErrorKind::NotFound)
}

fn ours(m: &Metadata) -> bool {
    m.uid() == unsafe { libc::geteuid() } && m.nlink() == 1
}

fn unchanged(path: &Path, old: &Metadata) -> bool {
    path.symlink_metadata().is_ok_and(|m| {
        (m.dev(), m.ino(), m.ctime(), m.ctime_nsec())
            == (old.dev(), old.ino(), old.ctime(), old.ctime_nsec())
    })
}

// SIGKILL can leave both the PID lock and the filesystem socket behind.
// Never infer death from a failed connection alone, or probe a live X server.
fn reclaim(lock: &Path, sock: &Path, sockets: &mut Option<Vec<u8>>, recover: bool) -> bool {
    let Ok(m) = lock.symlink_metadata() else {
        return false;
    };
    if !ours(&m) || !m.is_file() || m.len() > 32 {
        return false;
    }
    let Ok(file) = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(lock)
    else {
        return false;
    };
    let mut text = String::new();
    if file.take(33).read_to_string(&mut text).is_err() {
        return false;
    }
    let Ok(pid) = text.trim().parse::<i32>() else {
        return false;
    };
    if pid <= 1
        || unsafe { libc::kill(pid, 0) } == 0
        || io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
    {
        return false;
    }

    // Check both Unix namespaces, including listeners without a filesystem entry.
    let table = sockets.get_or_insert_with(|| fs::read("/proc/net/unix").unwrap_or_default());
    if !table.starts_with(b"Num")
        || table
            .split(|&c| c == b'\n')
            .any(|line| line.ends_with(sock.as_os_str().as_encoded_bytes()))
    {
        return false;
    }
    match sock.symlink_metadata() {
        Ok(s) if ours(&s) && s.file_type().is_socket() => {
            if !unchanged(lock, &m)
                || !unchanged(sock, &s)
                || (recover && fs::remove_file(sock).is_err())
            {
                return false;
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        _ => return false,
    }
    !recover || (absent(sock) && unchanged(lock, &m) && fs::remove_file(lock).is_ok())
}

// Keep ownership through fallible startup and every exit from the service loop.
pub struct Server(pub Child);

impl Drop for Server {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(None)) {
            return;
        }
        // Child::kill sends SIGKILL. Give Xvnc time to unlink its own files.
        unsafe {
            libc::kill(self.0.id() as i32, libc::SIGTERM);
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if !matches!(self.0.try_wait(), Ok(None)) {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::{fs::symlink, net::UnixListener};
    use std::path::PathBuf;

    struct Slot(PathBuf);

    impl Slot {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!("bench-slot-{}", rand::random::<u64>()));
            fs::create_dir(&root).unwrap();
            Self(root)
        }

        fn lock(&self) -> PathBuf {
            self.0.join(".X99-lock")
        }
        fn sock(&self) -> PathBuf {
            self.0.join("X99")
        }
        fn check(&self) -> bool {
            reclaim(&self.lock(), &self.sock(), &mut None, true)
        }
        fn orphan(&self) {
            fs::write(self.lock(), " 2147483647\n").unwrap();
            drop(UnixListener::bind(self.sock()).unwrap());
        }
    }

    impl Drop for Slot {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn reclaims_dead_server_and_partial_lock() {
        let slot = Slot::new();
        slot.orphan();
        assert!(slot.check());
        assert!(absent(&slot.lock()) && absent(&slot.sock()));
        slot.orphan();
        fs::remove_file(slot.sock()).unwrap();
        assert!(slot.check());
    }

    #[test]
    fn preserves_live_pid_and_unparseable_locks() {
        let slot = Slot::new();
        slot.orphan();
        for pid in [
            std::process::id().to_string(),
            "bad".into(),
            "0".into(),
            "-3".into(),
        ] {
            fs::write(slot.lock(), pid).unwrap();
            assert!(!slot.check());
            assert!(slot.lock().exists() && slot.sock().exists());
        }
    }

    #[test]
    fn preserves_live_socket_even_if_pid_is_stale() {
        let slot = Slot::new();
        fs::write(slot.lock(), "2147483647").unwrap();
        let _server = UnixListener::bind(slot.sock()).unwrap();
        assert!(!slot.check());
        assert!(slot.lock().exists() && slot.sock().exists());
    }

    #[test]
    fn refuses_symlinks_unexpected_files_and_missing_kernel_state() {
        let slot = Slot::new();
        slot.orphan();
        assert!(!reclaim(
            &slot.lock(),
            &slot.sock(),
            &mut Some(vec![]),
            true
        ));
        fs::remove_file(slot.sock()).unwrap();
        fs::write(slot.sock(), "2147483647").unwrap();
        assert!(!slot.check());
        fs::remove_file(slot.lock()).unwrap();
        symlink(slot.sock(), slot.lock()).unwrap();
        assert!(!slot.check());
        assert!(slot.lock().is_symlink() && slot.sock().exists());
    }

    #[test]
    fn full_range_recovers_110_orphans_and_preserves_10_live_locks() {
        let root = Slot::new();
        fs::create_dir(root.0.join(".X11-unix")).unwrap();
        for n in RANGE {
            fs::write(
                root.0.join(format!(".X{n}-lock")),
                std::process::id().to_string(),
            )
            .unwrap();
        }
        let full = scan(&root.0, false);
        assert!(full.exhausted());
        assert_eq!(scan(&root.0, true).first, None);
        for n in 90..200 {
            fs::write(root.0.join(format!(".X{n}-lock")), "2147483647").unwrap();
            drop(UnixListener::bind(root.0.join(format!(".X11-unix/X{n}"))).unwrap());
        }
        for _ in 0..2 {
            let report = scan(&root.0, false);
            assert_eq!(
                (report.total, report.free, report.reclaimable),
                (120, 0, 110)
            );
            assert!(!report.exhausted());
        }
        assert_eq!(scan(&root.0, true).first, Some(90));
        let clean = scan(&root.0, false);
        assert_eq!((clean.free, clean.reclaimable), (110, 0));
        for n in 80..90 {
            assert!(root.0.join(format!(".X{n}-lock")).exists());
        }
    }
}
