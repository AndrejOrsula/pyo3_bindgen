use serde::Serialize;
use std::collections::BTreeMap;
use std::ffi::CString;
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

static SINGLE_THREADED_BEFORE_SECCOMP: AtomicBool = AtomicBool::new(false);

#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
pub(crate) fn install_worker_seccomp() -> bool {
    // libc FFI is required because this crate has no safe wrapper for installing
    // Linux seccomp BPF filters with `prctl`.
    const BPF_LD_W_ABS: u16 = 0x20;
    const BPF_JMP_JEQ_K: u16 = 0x15;
    const BPF_JMP_JSET_K: u16 = 0x45;
    const BPF_RET_K: u16 = 0x06;
    const SECCOMP_RET_ALLOW: u32 = 0x7fff_0000;
    const SECCOMP_RET_ERRNO: u32 = 0x0005_0000;
    const SECCOMP_RET_KILL_PROCESS: u32 = 0x8000_0000;
    const SECCOMP_RET_ENOSYS: u32 = SECCOMP_RET_ERRNO | libc::ENOSYS as u32;
    const OFFSET_ARCH: u32 = 4;
    const OFFSET_SYSCALL: u32 = 0;
    const OFFSET_ARGUMENT_0: u32 = 16;
    const NAMESPACE_CLONE_FLAGS: u32 = 0x0200_0000 // CLONE_NEWCGROUP
        | 0x0400_0000 // CLONE_NEWUTS
        | 0x0800_0000 // CLONE_NEWIPC
        | 0x1000_0000 // CLONE_NEWUSER
        | 0x2000_0000 // CLONE_NEWPID
        | 0x4000_0000 // CLONE_NEWNET
        | 0x0002_0000 // CLONE_NEWNS
        | 0x0000_0080; // CLONE_NEWTIME

    let Ok(tasks) = std::fs::read_dir("/proc/self/task") else {
        return false;
    };
    let mut tasks = tasks;
    if tasks.next().is_none() || tasks.next().is_some() {
        return false;
    }
    SINGLE_THREADED_BEFORE_SECCOMP.store(true, Ordering::Release);

    #[cfg(target_arch = "x86_64")]
    const AUDIT_ARCH: u32 = 0xc000_003e;
    #[cfg(target_arch = "aarch64")]
    const AUDIT_ARCH: u32 = 0xc000_00b7;

    fn instruction(
        code: u16,
        jump_if_true: u8,
        jump_if_false: u8,
        constant: u32,
    ) -> libc::sock_filter {
        libc::sock_filter {
            code,
            jt: jump_if_true,
            jf: jump_if_false,
            k: constant,
        }
    }

    let mut filter = vec![
        instruction(BPF_LD_W_ABS, 0, 0, OFFSET_ARCH),
        instruction(BPF_JMP_JEQ_K, 1, 0, AUDIT_ARCH),
        instruction(BPF_RET_K, 0, 0, SECCOMP_RET_KILL_PROCESS),
        instruction(BPF_LD_W_ABS, 0, 0, OFFSET_SYSCALL),
    ];
    #[cfg(target_arch = "x86_64")]
    filter.extend([
        instruction(BPF_JMP_JSET_K, 0, 1, 0x4000_0000), // Reject the x32 syscall ABI.
        instruction(BPF_RET_K, 0, 0, SECCOMP_RET_KILL_PROCESS),
    ]);

    for syscall in [
        libc::SYS_mount,
        libc::SYS_umount2,
        libc::SYS_pivot_root,
        libc::SYS_chroot,
        libc::SYS_unshare,
        libc::SYS_setns,
        libc::SYS_fsopen,
        libc::SYS_fsconfig,
        libc::SYS_fsmount,
        libc::SYS_move_mount,
        libc::SYS_open_tree,
        libc::SYS_mount_setattr,
    ] {
        filter.push(instruction(BPF_JMP_JEQ_K, 0, 1, syscall as u32));
        filter.push(instruction(
            BPF_RET_K,
            0,
            0,
            SECCOMP_RET_ERRNO | libc::EPERM as u32,
        ));
    }

    // clone3 is denied with ENOSYS so libc and Rust can fall back to clone.
    filter.extend([
        instruction(BPF_JMP_JEQ_K, 0, 1, libc::SYS_clone3 as u32),
        instruction(BPF_RET_K, 0, 0, SECCOMP_RET_ENOSYS),
        instruction(BPF_JMP_JEQ_K, 0, 3, libc::SYS_clone as u32),
        instruction(BPF_LD_W_ABS, 0, 0, OFFSET_ARGUMENT_0),
        instruction(BPF_JMP_JSET_K, 0, 1, NAMESPACE_CLONE_FLAGS),
        instruction(BPF_RET_K, 0, 0, SECCOMP_RET_ERRNO | libc::EPERM as u32),
        instruction(BPF_RET_K, 0, 0, SECCOMP_RET_ALLOW),
    ]);

    // SAFETY: PR_SET_NO_NEW_PRIVS takes scalar arguments and does not dereference pointers.
    if filter.len() > u16::MAX as usize
        || unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) } != 0
    {
        return false;
    }
    let mut program = libc::sock_fprog {
        len: filter.len() as u16,
        filter: filter.as_mut_ptr(),
    };
    // SAFETY: `program` points to a live BPF instruction slice for the duration of prctl.
    if unsafe {
        libc::prctl(
            libc::PR_SET_SECCOMP,
            libc::SECCOMP_MODE_FILTER,
            &mut program as *mut libc::sock_fprog as libc::c_ulong,
            0,
            0,
        )
    } != 0
    {
        return false;
    }
    // SAFETY: PR_GET_SECCOMP and PR_GET_NO_NEW_PRIVS do not dereference pointers.
    unsafe {
        libc::prctl(libc::PR_GET_SECCOMP, 0, 0, 0, 0) == libc::SECCOMP_MODE_FILTER as libc::c_int
            && libc::prctl(libc::PR_GET_NO_NEW_PRIVS, 0, 0, 0, 0) == 1
    }
}

#[cfg(not(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
)))]
pub(crate) fn install_worker_seccomp() -> bool {
    false
}

const TMPFS_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Serialize)]
pub(crate) struct Evidence {
    pub memory_max: String,
    pub memory_swap_max: String,
    pub pids_max: String,
    pub tmpfs_bytes: u64,
    pub tmpfs_nosuid: bool,
    pub tmpfs_nodev: bool,
    pub tmpfs_noexec: bool,
    pub cap_eff: String,
    pub cap_bnd: String,
    pub network_namespace: bool,
    pub root_readonly: bool,
    pub dev_readonly: bool,
    pub proc_readonly: bool,
    pub other_mounts_readonly: bool,
    pub tmpfs_overflow_denied: bool,
    pub seccomp_filter_installed: bool,
    pub no_new_privs: bool,
    pub namespace_creation_denied: bool,
    pub mount_denied: bool,
    pub single_threaded_before_filter: bool,
}

// The standard library exposes neither seccomp state nor raw syscalls;
// libc lets this probe verify the filter's kernel-enforced error responses.
pub(crate) fn evidence() -> Evidence {
    let cgroup = cgroup_dir();
    let mount_options = tmp_mount_options();
    Evidence {
        memory_max: read(&cgroup.join("memory.max")),
        memory_swap_max: read(&cgroup.join("memory.swap.max")),
        pids_max: read(&cgroup.join("pids.max")),
        tmpfs_bytes: tmpfs_capacity(),
        tmpfs_nosuid: mount_options.contains("nosuid"),
        tmpfs_nodev: mount_options.contains("nodev"),
        tmpfs_noexec: mount_options.contains("noexec"),
        cap_eff: read_status("CapEff"),
        cap_bnd: read_status("CapBnd"),
        network_namespace: network_isolated(),
        root_readonly: root_is_readonly(),
        dev_readonly: mount_readonly("/dev"),
        proc_readonly: mount_readonly("/proc"),
        other_mounts_readonly: other_mounts_readonly(),
        tmpfs_overflow_denied: tmpfs_overflow_denied(),
        seccomp_filter_installed: seccomp_filter_installed(),
        no_new_privs: no_new_privs(),
        namespace_creation_denied: namespace_creation_denied(),
        mount_denied: mount_denied(),
        single_threaded_before_filter: SINGLE_THREADED_BEFORE_SECCOMP.load(Ordering::Acquire),
    }
}

fn seccomp_filter_installed() -> bool {
    // SAFETY: PR_GET_SECCOMP does not dereference pointers.
    unsafe {
        libc::prctl(libc::PR_GET_SECCOMP, 0, 0, 0, 0) == libc::SECCOMP_MODE_FILTER as libc::c_int
    }
}

fn no_new_privs() -> bool {
    // SAFETY: PR_GET_NO_NEW_PRIVS does not dereference pointers.
    unsafe { libc::prctl(libc::PR_GET_NO_NEW_PRIVS, 0, 0, 0, 0) == 1 }
}

fn namespace_creation_denied() -> bool {
    // SAFETY: This probe intentionally requests user and mount namespace creation.
    let unshare = unsafe { libc::unshare(libc::CLONE_NEWUSER | libc::CLONE_NEWNS) };
    let unshare_denied =
        unshare == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM);

    // CLONE_VM with a null stack is invalid and cannot create a child if filtering fails.
    // SAFETY: The namespace request must be denied before kernel argument validation.
    let clone = unsafe {
        libc::syscall(
            libc::SYS_clone,
            (libc::CLONE_NEWUSER | libc::CLONE_NEWNS | libc::CLONE_VM | libc::SIGCHLD)
                as libc::c_ulong,
            0,
            0,
            0,
            0,
        )
    };
    let clone_denied =
        clone == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM);

    // SAFETY: Null clone3 arguments are invalid; the filter must return ENOSYS first.
    let clone3 = unsafe {
        libc::syscall(
            libc::SYS_clone3,
            std::ptr::null::<libc::c_void>(),
            0 as libc::c_ulong,
        )
    };
    let clone3_denied =
        clone3 == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ENOSYS);
    unshare_denied && clone_denied && clone3_denied
}

fn mount_denied() -> bool {
    // Null arguments are intentionally invalid; seccomp must reject before kernel parsing.
    // SAFETY: The syscall is filtered before dereferencing these null pointers.
    let mount = unsafe {
        libc::mount(
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            std::ptr::null(),
        )
    };
    let mount_denied =
        mount == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM);
    let other_mount_syscalls = [
        libc::SYS_umount2,
        libc::SYS_pivot_root,
        libc::SYS_chroot,
        libc::SYS_fsopen,
        libc::SYS_fsconfig,
        libc::SYS_fsmount,
        libc::SYS_move_mount,
        libc::SYS_open_tree,
        libc::SYS_mount_setattr,
    ];
    mount_denied
        && other_mount_syscalls.iter().all(|syscall| {
            // SAFETY: All-zero arguments are invalid; the filter must reject by syscall id.
            let result = unsafe {
                libc::syscall(
                    *syscall,
                    0 as libc::c_ulong,
                    0 as libc::c_ulong,
                    0 as libc::c_ulong,
                    0 as libc::c_ulong,
                    0 as libc::c_ulong,
                    0 as libc::c_ulong,
                )
            };
            result == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
        })
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path)
        .map(|value| value.trim().to_owned())
        .unwrap_or_default()
}

fn cgroup_dir() -> PathBuf {
    let path = std::fs::read_to_string("/proc/self/cgroup")
        .ok()
        .and_then(|contents| {
            contents.lines().find_map(|line| {
                let (hierarchy, relative) = line.split_once("::")?;
                (hierarchy == "0").then(|| relative.to_owned())
            })
        })
        .unwrap_or_default();
    let mut result = PathBuf::from("/sys/fs/cgroup");
    for part in path.split('/').filter(|part| !part.is_empty()) {
        if part == "." || part == ".." {
            return PathBuf::new();
        }
        result.push(part);
    }
    result
}

fn read_status(name: &str) -> String {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| {
            status
                .lines()
                .find(|line| line.starts_with(&format!("{name}:")))
                .map(|line| {
                    line.split_whitespace()
                        .nth(1)
                        .unwrap_or_default()
                        .to_owned()
                })
        })
        .unwrap_or_default()
}

fn tmp_mount_options() -> String {
    mount_options("/tmp")
}

fn mount_options(mountpoint: &str) -> String {
    std::fs::read_to_string("/proc/self/mountinfo")
        .ok()
        .and_then(|mounts| {
            mounts.lines().find_map(|line| {
                let (before, _) = line.split_once(" - ")?;
                let fields: Vec<_> = before.split_whitespace().collect();
                if fields.get(4).copied() != Some(mountpoint) {
                    return None;
                }
                Some(fields.get(5).copied().unwrap_or_default().to_owned())
            })
        })
        .unwrap_or_default()
}

fn mount_readonly(mountpoint: &str) -> bool {
    let Ok(mounts) = std::fs::read_to_string("/proc/self/mountinfo") else {
        return false;
    };
    let target = Path::new(mountpoint);
    let mut covering_mount = None;
    for line in mounts.lines() {
        let Some((before, _)) = line.split_once(" - ") else {
            return false;
        };
        let fields: Vec<_> = before.split_whitespace().collect();
        let (Some(path), Some(options)) = (fields.get(4), fields.get(5)) else {
            return false;
        };
        let path = Path::new(path);
        if target.starts_with(path) {
            let depth = path.components().count();
            let readonly = options.split(',').any(|option| option == "ro");
            if covering_mount.is_none_or(|(current_depth, _)| depth >= current_depth) {
                covering_mount = Some((depth, readonly));
            }
        }
    }
    covering_mount.is_some_and(|(_, readonly)| readonly)
}

fn other_mounts_readonly() -> bool {
    let Some(mounts) = std::fs::read_to_string("/proc/self/mountinfo").ok() else {
        return false;
    };
    let mut visible_mounts = BTreeMap::new();
    for line in mounts.lines() {
        let Some((before, after)) = line.split_once(" - ") else {
            return false;
        };
        let fields: Vec<_> = before.split_whitespace().collect();
        let Some(mountpoint) = fields.get(4).copied() else {
            return false;
        };
        let Some(mount_options) = fields.get(5).copied() else {
            return false;
        };
        let Some(filesystem) = after.split_whitespace().next() else {
            return false;
        };
        // Repeated mountpoints represent stacked mounts; the last entry is visible.
        visible_mounts.insert(
            mountpoint.to_owned(),
            (filesystem.to_owned(), mount_options.to_owned()),
        );
    }
    let Some((tmpfs, options)) = visible_mounts.get("/tmp") else {
        return false;
    };
    if tmpfs != "tmpfs" || !options.split(',').any(|option| option == "rw") {
        return false;
    }
    visible_mounts.iter().all(|(mountpoint, (_, options))| {
        mountpoint == "/tmp" || options.split(',').any(|option| option == "ro")
    })
}

fn root_is_readonly() -> bool {
    let suffix = std::process::id();
    let root_file = format!("/probe-root-write-{suffix}");
    let runtime_file = format!("/usr/bin/.ir-service-write-probe-{suffix}");
    let runtime_parent = format!("/usr/bin/.ir-service-parent-probe-{suffix}");
    readonly_file_creation(&root_file)
        && readonly_file_creation(&runtime_file)
        && readonly_directory_creation(&runtime_parent)
}

fn readonly_file_creation(path: &str) -> bool {
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
    {
        Err(error) => error.raw_os_error() == Some(libc::EROFS),
        Ok(file) => {
            drop(file);
            let _ = std::fs::remove_file(path);
            false
        }
    }
}

fn readonly_directory_creation(path: &str) -> bool {
    match std::fs::create_dir(path) {
        Err(error) => error.raw_os_error() == Some(libc::EROFS),
        Ok(()) => {
            let nested_file = Path::new(path).join("probe");
            if let Ok(file) = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&nested_file)
            {
                drop(file);
                let _ = std::fs::remove_file(nested_file);
            }
            let _ = std::fs::remove_dir(path);
            false
        }
    }
}

fn tmpfs_overflow_denied() -> bool {
    use std::io::Write;

    const CHUNK_BYTES: usize = 64 * 1024;
    let path = "/tmp/.ir-service-tmpfs-overflow-probe";
    let Ok(mut file) = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
    else {
        return false;
    };
    let bytes = vec![0x5a; CHUNK_BYTES];
    let mut attempted_bytes = 0_u64;
    let overflow_denied = loop {
        if attempted_bytes >= TMPFS_BYTES.saturating_add(CHUNK_BYTES as u64) {
            break false;
        }
        attempted_bytes = attempted_bytes.saturating_add(CHUNK_BYTES as u64);
        match file.write_all(&bytes) {
            Ok(()) => {}
            Err(error) => {
                break attempted_bytes >= TMPFS_BYTES && error.raw_os_error() == Some(libc::ENOSPC);
            }
        }
    };
    drop(file);
    let removed = std::fs::remove_file(path).is_ok();
    overflow_denied && removed
}

fn tmpfs_capacity() -> u64 {
    let Ok(path) = CString::new("/tmp") else {
        return 0;
    };
    let mut stats = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: path is a NUL-terminated static path and stats points to writable storage.
    let status = unsafe { libc::statvfs(path.as_ptr(), stats.as_mut_ptr()) };
    if status != 0 {
        return 0;
    }
    // SAFETY: statvfs initialized the output after returning success.
    let stats = unsafe { stats.assume_init() };
    stats.f_blocks.saturating_mul(stats.f_frsize)
}

fn network_isolated() -> bool {
    let probe_addr = std::env::var("IR_SERVICE_NETWORK_PROBE_ADDR")
        .ok()
        .and_then(|value| value.parse::<SocketAddr>().ok());
    let probe_denied = probe_addr
        .is_some_and(|addr| TcpStream::connect_timeout(&addr, Duration::from_millis(200)).is_err());
    let routes_are_loopback_only =
        std::fs::read_to_string("/proc/net/route")
            .ok()
            .is_some_and(|routes| {
                routes
                    .lines()
                    .skip(1)
                    .all(|line| line.split_whitespace().next() == Some("lo"))
            });
    let devices_are_loopback_only =
        std::fs::read_to_string("/proc/net/dev")
            .ok()
            .is_some_and(|devices| {
                let names: Vec<_> = devices
                    .lines()
                    .skip(2)
                    .filter_map(|line| line.split_once(':').map(|(name, _)| name.trim()))
                    .collect();
                names.as_slice() == ["lo"]
            });
    probe_denied && routes_are_loopback_only && devices_are_loopback_only
}
