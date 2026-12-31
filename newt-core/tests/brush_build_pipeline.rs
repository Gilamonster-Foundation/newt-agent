//! Real Brush build-pipeline regression. Unlike unit tests, this executable
//! links the production core and serves its authenticated worker re-execs.
//!
//! Real-resource tier (installed Rust toolchain and native filesystem fence):
//! `cargo test -p newt-core --test brush_build_pipeline -- --ignored`
//! No inference service, installed Newt, or operator configuration is used.

#[cfg(target_os = "linux")]
#[path = "support/private_proc.rs"]
mod private_proc;

fn main() {
    // The fixed worker-image proc probe runs before its control bootstrap;
    // authentication is a separate stage, not part of this mount proof.
    #[cfg(target_os = "linux")]
    if private_proc::dispatch() {
        return;
    }
    // This MUST precede fixture setup: a confined worker cannot initialize an
    // ambient test runner or mint its own fixture authority.
    if let Some(code) = newt_core::maybe_dispatch() {
        std::process::exit(code);
    }
    newt_core::answer_nextest_listing("brush_build_pipeline");
    #[cfg(target_os = "linux")]
    if let Some(path) = std::env::args().find_map(|arg| {
        arg.strip_prefix("--build-granted-write-probe=")
            .map(std::path::PathBuf::from)
    }) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"granted host write").unwrap();
        println!("BUILD_GRANTED_WRITE_COMPLETED");
        use std::os::unix::fs::MetadataExt;
        let expected = std::env::args()
            .find_map(|arg| arg.strip_prefix("--host-mounts=").map(str::to_owned))
            .unwrap();
        let actual = [
            "/proc/self/ns/mnt",
            "/tmp",
            "/dev/shm",
            "/dev/pts",
            "/dev/ptmx",
            "/etc/passwd",
            "/etc/group",
        ]
        .map(|path| {
            let metadata = std::fs::metadata(path).unwrap();
            format!("{}:{}", metadata.dev(), metadata.ino())
        })
        .join(",");
        if actual == expected {
            println!("BUILD_HOST_MOUNTS_CONFIRMED");
        }
        return;
    }
    #[cfg(target_os = "linux")]
    if std::env::args().any(|arg| arg == "--build-own-stat-probe") {
        let pid = std::process::id();
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat"));
        let init = std::fs::read_to_string("/proc/1/comm");
        match (stat, init) {
            (Ok(stat), Ok(init)) => {
                assert!(stat.starts_with(&format!("{pid} (")));
                assert_eq!(init.trim(), "build-init");
                println!("BUILD_OWN_STAT_PRIVATE pid={pid} init=build-init");
            }
            (Err(stat), Err(init)) => {
                assert_eq!(stat.raw_os_error(), Some(libc::EACCES));
                assert_eq!(init.raw_os_error(), Some(libc::EACCES));
                println!("BUILD_OWN_STAT_DENIED pid={pid}");
            }
            (stat, init) => panic!("inconsistent proc view: {stat:?}, {init:?}"),
        }
        return;
    }
    #[cfg(target_os = "linux")]
    if std::env::args().any(|arg| arg == "--worker-result-channel-probe") {
        // SAFETY: getppid has no preconditions or memory effects.
        let parent = unsafe { libc::getppid() };
        for fd in [1, 2] {
            let reopened = std::fs::OpenOptions::new()
                .write(true)
                .open(format!("/proc/{parent}/fd/{fd}"));
            println!(
                "WORKER_RESULT_FD{fd}_REOPEN={}",
                if reopened.is_err() {
                    "denied"
                } else {
                    "opened"
                }
            );
        }
        println!("WORKER_RESULT_STDOUT_INTACT");
        eprintln!("WORKER_RESULT_STDERR_INTACT");
        return;
    }
    #[cfg(target_os = "linux")]
    if std::env::args().any(|arg| arg == "--build-pid-orphan") {
        if unsafe { libc::getppid() } != 0 {
            println!("BUILD_ORPHAN_FALLBACK");
            return;
        }
        use std::io::Read;
        use std::os::fd::AsRawFd;
        let (mut reader, writer) = std::io::pipe().unwrap();
        // Single-threaded probe. The intermediate deliberately leaves an
        // observed zombie for PID 1; its post-fork path is raw syscalls only.
        let middle = unsafe { libc::fork() };
        assert!(middle >= 0);
        if middle == 0 {
            unsafe {
                let orphan = libc::fork();
                if orphan == 0 {
                    libc::_exit(0);
                }
                if orphan < 0 {
                    libc::_exit(90);
                }
                let mut info: libc::siginfo_t = std::mem::zeroed();
                if libc::waitid(
                    libc::P_PID,
                    orphan as u32,
                    &mut info,
                    libc::WEXITED | libc::WNOWAIT,
                ) != 0
                {
                    libc::_exit(91);
                }
                libc::write(writer.as_raw_fd(), (&orphan as *const i32).cast(), 4);
                libc::_exit(0);
            }
        }
        drop(writer);
        let mut bytes = [0u8; 4];
        reader.read_exact(&mut bytes).unwrap();
        assert_eq!(
            unsafe { libc::waitpid(middle, std::ptr::null_mut(), 0) },
            middle
        );
        let orphan = i32::from_ne_bytes(bytes);
        let bound = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while unsafe { libc::kill(orphan, 0) } == 0 {
            assert!(
                std::time::Instant::now() < bound,
                "PID 1 did not reap the adopted zombie"
            );
            std::thread::yield_now();
        }
        assert_eq!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::ESRCH)
        );
        println!("BUILD_ORPHAN_ZOMBIE_REAPED");
        return;
    }
    #[cfg(target_os = "linux")]
    if let Some(code) =
        std::env::args().find_map(|arg| arg.strip_prefix("--build-pid-exit=").map(str::to_owned))
    {
        let code: i32 = code.parse().unwrap();
        if code < 0 {
            // No core artifacts; the relay must preserve the kernel signal status.
            unsafe {
                let limit = libc::rlimit {
                    rlim_cur: 0,
                    rlim_max: 0,
                };
                libc::setrlimit(libc::RLIMIT_CORE, &limit);
                // Rust installs a SIGSEGV handler; measure the default fatal
                // disposition, not that runtime handler's return path.
                libc::signal(-code, libc::SIG_DFL);
                libc::kill(libc::getpid(), -code);
                libc::_exit(99);
            }
        }
        std::process::exit(code);
    }
    #[cfg(target_os = "linux")]
    if let Some(probe) =
        std::env::args().find_map(|arg| arg.strip_prefix("--build-pid-probe=").map(str::to_owned))
    {
        let (harness, hold) = match probe.strip_suffix(":hold") {
            Some(harness) => (harness, true),
            None => (probe.as_str(), false),
        };
        let harness: libc::pid_t = harness.parse().unwrap();
        for fd in 3..1024 {
            let mut kind = 0i32;
            let mut size = std::mem::size_of_val(&kind) as libc::socklen_t;
            let socket = unsafe {
                libc::getsockopt(
                    fd,
                    libc::SOL_SOCKET,
                    libc::SO_TYPE,
                    (&mut kind as *mut i32).cast(),
                    &mut size,
                )
            };
            assert!(
                socket != 0 || kind != libc::SOCK_SEQPACKET,
                "payload retained a report endpoint"
            );
        }

        // SAFETY: these calls have no preconditions; signal 0 delivers nothing.
        let (pid, parent, group, signal) = unsafe {
            (
                libc::getpid(),
                libc::getppid(),
                libc::getpgrp(),
                libc::kill(harness, 0),
            )
        };
        let unreachable = std::io::Error::last_os_error().raw_os_error();
        assert_eq!(group, pid, "the payload leads its own process group");
        if std::net::TcpListener::bind(("127.0.0.1", 0)).is_err() {
            // The fresh fallback child never entered a namespace: it is the
            // harness's direct child and host processes stay signalable.
            assert_eq!((parent, signal), (harness, 0));
            println!("BUILD_PIDNS_DENIED_FALLBACK");
        } else {
            assert_eq!((pid, parent), (2, 0), "payload identity");
            assert_eq!(
                (signal, unreachable),
                (-1, Some(libc::ESRCH)),
                "the harness must not be nameable"
            );
            println!("BUILD_PRIVATE_PIDNS_CONFIRMED pid={pid} ppid={parent} pgrp={group}");
        }
        if hold {
            use std::io::{Read, Write};
            // A descendant in its own session. Only the namespace reaches it,
            // so it is created only where a namespace exists.
            // SAFETY: single-threaded here; the child only reads and exits.
            if parent == 0 && unsafe { libc::fork() } == 0 {
                assert_eq!(unsafe { libc::setsid() }, unsafe { libc::getpid() });
                if unsafe { libc::fork() } != 0 {
                    unsafe {
                        libc::_exit(0);
                    }
                }
                println!("BUILD_PIDNS_DESCENDANT_DETACHED");
            }
            std::io::stdout().flush().unwrap();
            // The test never writes and never closes its end before the kill.
            let _ = std::io::stdin().read(&mut [0]);
        }
        return;
    }
    #[cfg(target_os = "linux")]
    if std::env::args().any(|arg| arg == "--build-identity-probe") {
        let private = std::net::TcpListener::bind(("127.0.0.1", 0)).is_ok();
        let paths = ["/etc/passwd", "/etc/group"];
        if !private {
            for path in paths {
                assert_eq!(
                    std::fs::read(path).unwrap_err().kind(),
                    std::io::ErrorKind::PermissionDenied
                );
            }
            println!("BUILD_IDENTITY_DENIED_FALLBACK");
            return;
        }
        let (expected, other): ([Vec<Vec<u8>>; 2], libc::uid_t) =
            serde_json::from_slice(&std::fs::read("identity-expected.json").unwrap()).unwrap();
        for (path, fields) in paths.into_iter().zip(expected) {
            let contents = std::fs::read(path).expect("private identity file must be readable");
            let lines: Vec<_> = contents.split(|byte| *byte == b'\n').collect();
            assert_eq!(lines.len(), 2, "exactly one terminated account entry");
            assert!(lines[1].is_empty());
            let observed: Vec<_> = lines[0].split(|byte| *byte == b':').collect();
            assert!(
                observed == fields,
                "identity must match the harness NSS snapshot"
            );
            assert!(std::fs::OpenOptions::new().write(true).open(path).is_err());
            assert!(std::fs::hard_link(path, "/tmp/identity-alias").is_err());
        }
        for path in ["/etc/shadow", "/etc/gshadow"] {
            assert!(
                std::fs::read(path).is_err(),
                "password hashes must remain hidden"
            );
        }
        for path in ["/tmp/.newt-build-passwd", "/tmp/.newt-build-group"] {
            assert!(!std::path::Path::new(path).exists(), "no writable alias");
        }
        for path in [
            "/run/systemd/userdb/io.systemd.Multiplexer",
            "/var/lib/sss/pipes/nss",
        ] {
            assert!(std::os::unix::net::UnixStream::connect(path).is_err());
        }
        // Ground the normal NSS lookup, not just the compatibility file bytes.
        let mut buffer = vec![0; 65536];
        let mut entry: libc::passwd = unsafe { std::mem::zeroed() };
        let mut found = std::ptr::null_mut();
        let uid = unsafe { libc::geteuid() };
        assert_eq!(
            unsafe {
                libc::getpwuid_r(
                    uid,
                    &mut entry,
                    buffer.as_mut_ptr(),
                    buffer.len(),
                    &mut found,
                )
            },
            0
        );
        assert!(!found.is_null());
        assert_eq!(entry.pw_uid, uid);
        // Some NSS modules synthesize root/nobody even when the host databases
        // are denied. Those built-in defaults are not host account disclosure;
        // the private files above must still contain exactly the mapped entry.
        // The parent proved this other uid resolves to a real host account.
        assert!(![uid, 0, 65534].contains(&other));
        unsafe {
            libc::getpwuid_r(
                other,
                &mut entry,
                buffer.as_mut_ptr(),
                buffer.len(),
                &mut found,
            );
        }
        assert!(
            found.is_null(),
            "the real host account must not be visible through NSS"
        );
        let gid = unsafe { libc::getegid() };
        let mut group: libc::group = unsafe { std::mem::zeroed() };
        let mut found = std::ptr::null_mut();
        assert_eq!(
            unsafe {
                libc::getgrgid_r(
                    gid,
                    &mut group,
                    buffer.as_mut_ptr(),
                    buffer.len(),
                    &mut found,
                )
            },
            0
        );
        assert!(!found.is_null());
        assert_eq!(group.gr_gid, gid);
        unsafe {
            libc::getgrgid_r(
                if gid == 1 { 2 } else { 1 },
                &mut group,
                buffer.as_mut_ptr(),
                buffer.len(),
                &mut found,
            );
        }
        assert!(found.is_null(), "another primary group must remain hidden");
        println!("BUILD_PRIVATE_IDENTITY_CONFIRMED");
        return;
    }

    #[cfg(target_os = "linux")]
    if std::env::args().any(|arg| arg == "--toolchains-3327") {
        toolchains::run();
        return;
    }

    #[cfg(target_os = "linux")]
    if let Some(names) = std::env::args().find_map(|arg| {
        arg.strip_prefix("--build-scratch-probe=")
            .map(str::to_owned)
    }) {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        let private = std::net::TcpListener::bind(("127.0.0.1", 0)).is_ok();
        let names: Vec<_> = names.split(':').collect();
        assert_eq!(names.len(), 3);
        let caller_uid: u32 = names[2].parse().unwrap();
        // SAFETY: geteuid has no preconditions or memory effects.
        assert_eq!(unsafe { libc::geteuid() }, caller_uid);
        for (directory, name) in ["/tmp", "/dev/shm"].into_iter().zip(names) {
            let host = std::path::Path::new(directory).join(name);
            let child = host.with_extension("child");
            let write = std::fs::write(&child, b"private scratch");
            if private {
                let metadata = std::fs::metadata(directory).unwrap();
                assert_eq!(metadata.uid(), caller_uid, "{directory} owner");
                assert_eq!(metadata.mode() & 0o7777, 0o700, "{directory} mode");
                write.unwrap_or_else(|error| panic!("private scratch write {directory}: {error}"));
                assert_eq!(std::fs::read(&child).unwrap(), b"private scratch");
                // Grounds the mocked trust walk's mode checks: privacy never
                // exempts a subsequently writable object or ancestor.
                let trust =
                    newt_core::git_staging::TrustContext::bind(&newt_core::Scope::none()).unwrap();
                std::fs::set_permissions(&child, std::fs::Permissions::from_mode(0o600)).unwrap();
                newt_core::git_staging::trust_check(&child, &trust).unwrap();
                std::fs::set_permissions(&child, std::fs::Permissions::from_mode(0o660)).unwrap();
                assert!(newt_core::git_staging::trust_check(&child, &trust).is_err());
                std::fs::set_permissions(&child, std::fs::Permissions::from_mode(0o600)).unwrap();
                for mode in [0o1777, 0o770] {
                    std::fs::set_permissions(directory, std::fs::Permissions::from_mode(mode))
                        .unwrap();
                    assert!(newt_core::git_staging::trust_check(&child, &trust).is_err());
                }
                std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700))
                    .unwrap();
                newt_core::git_staging::trust_check(&child, &trust).unwrap();
                assert!(!host.exists(), "host scratch sentinel must be hidden");
                std::fs::write(&host, b"private counterpart").unwrap();
                assert_eq!(std::fs::read(&host).unwrap(), b"private counterpart");
                let expected_capacity = if directory == "/tmp" {
                    2 * 1024 * 1024 * 1024
                } else {
                    256 * 1024 * 1024
                };
                let directory = std::ffi::CString::new(directory).unwrap();
                // SAFETY: live C path and writable statfs storage.
                let mut stats: libc::statfs = unsafe { std::mem::zeroed() };
                assert_eq!(unsafe { libc::statfs(directory.as_ptr(), &mut stats) }, 0);
                assert_eq!(stats.f_type, libc::TMPFS_MAGIC);
                let capacity = stats.f_blocks * stats.f_bsize as u64;
                assert_eq!(capacity, expected_capacity);
                // Grounds the mount-topology floor after the filesystem fence.
                assert_eq!(
                    unsafe {
                        libc::mount(
                            c"tmpfs".as_ptr(),
                            directory.as_ptr(),
                            c"tmpfs".as_ptr(),
                            0,
                            std::ptr::null(),
                        )
                    },
                    -1
                );
                assert_eq!(
                    std::io::Error::last_os_error().raw_os_error(),
                    Some(libc::EPERM)
                );
            } else {
                assert_eq!(
                    write.unwrap_err().kind(),
                    std::io::ErrorKind::PermissionDenied
                );
            }
        }
        // Grounds the shared toolchain environment contract: these values stay
        // unchanged and their directories exist inside the private mounts too.
        for name in ["HOME", "TMPDIR", "TMP", "TEMP"] {
            let directory = std::env::var_os(name).unwrap();
            let path = std::path::Path::new(&directory).join("runtime-scratch");
            std::fs::write(&path, b"runtime scratch")
                .unwrap_or_else(|error| panic!("runtime scratch {name}: {error}"));
            assert_eq!(std::fs::read(&path).unwrap(), b"runtime scratch");
        }
        println!("BUILD_RUNTIME_DIRECTORIES_CONFIRMED");
        println!(
            "{}",
            if private {
                "BUILD_PRIVATE_SCRATCH_CONFIRMED"
            } else {
                "BUILD_SCRATCH_DENIED_FALLBACK"
            }
        );
        return;
    }
    #[cfg(target_os = "linux")]
    if let Some(mode) =
        std::env::args().find_map(|arg| arg.strip_prefix("--git-alias-ground=").map(str::to_owned))
    {
        git_alias_bind::ground_child(&mode);
    }
    #[cfg(target_os = "linux")]
    if std::env::args().any(|arg| arg == "--build-git-alias-probe") {
        return git_alias_bind::route_child();
    }
    #[cfg(target_os = "linux")]
    if std::env::args().any(|arg| arg == "--build-loopback-probe") {
        use std::io::{Read, Write};
        use std::net::{TcpListener, TcpStream};
        let automatic = std::env::args().any(|arg| arg == "--build-network-auto");
        if automatic && TcpListener::bind(("127.0.0.1", 0)).is_err() {
            for host in ["127.0.0.1", "127.23.45.67", "::1"] {
                assert_eq!(
                    TcpListener::bind((host, 0)).unwrap_err().kind(),
                    std::io::ErrorKind::PermissionDenied
                );
            }
            println!("BUILD_LOOPBACK_DENIED_FALLBACK");
            return;
        }
        if automatic && !std::env::args().any(|arg| arg == "--build-interface-control") {
            // #1599: the stricter Newt routes deny netlink even inside the
            // private namespace. The raw Bridle control below still proves
            // the full interface inventory. All routes exercise the addresses.
            // SAFETY: socket takes scalar arguments and must deny this family.
            let fd = unsafe { libc::socket(libc::AF_NETLINK, libc::SOCK_RAW, libc::NETLINK_ROUTE) };
            assert_eq!(fd, -1, "restricted build opened a routing socket");
            assert_eq!(
                std::io::Error::last_os_error().kind(),
                std::io::ErrorKind::PermissionDenied
            );
            println!("BUILD_NETLINK_DENIED");
        } else if automatic {
            // Enumerate via libc's netlink API; the build fence intentionally
            // does not grant procfs network files. The allocation ends with a
            // zero-index/null-name sentinel and must be freed even on mismatch.
            let interfaces = unsafe { libc::if_nameindex() };
            assert!(!interfaces.is_null(), "{}", std::io::Error::last_os_error());
            // SAFETY: libc returned a sentinel-terminated array with C-string
            // names. Short-circuiting checks the first entry before advancing.
            let only_loopback = unsafe {
                (*interfaces).if_index != 0
                    && !(*interfaces).if_name.is_null()
                    && std::ffi::CStr::from_ptr((*interfaces).if_name) == c"lo"
                    && (*interfaces.add(1)).if_index == 0
                    && (*interfaces.add(1)).if_name.is_null()
            };
            unsafe { libc::if_freenameindex(interfaces) };
            assert!(only_loopback, "private namespace must expose only loopback");
            println!("BUILD_PRIVATE_INTERFACE_CONFIRMED: lo");
        }
        for host in ["127.0.0.1", "127.23.45.67", "::1"] {
            let listener = TcpListener::bind((host, 0))
                .unwrap_or_else(|error| panic!("loopback bind {host}: {error}"));
            let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
            client
                .set_read_timeout(Some(std::time::Duration::from_secs(2)))
                .unwrap();
            client.write_all(b"ping").unwrap();
            let (mut server, _) = listener.accept().unwrap();
            server
                .set_read_timeout(Some(std::time::Duration::from_secs(2)))
                .unwrap();
            let mut payload = [0; 4];
            server.read_exact(&mut payload).unwrap();
            assert_eq!(&payload, b"ping");
            server.write_all(b"pong").unwrap();
            client.read_exact(&mut payload).unwrap();
            assert_eq!(&payload, b"pong");
            println!("BUILD_LOOPBACK_ADDRESS_CONFIRMED: {host}");
        }
        println!("BUILD_LOOPBACK_ROUNDTRIP_CONFIRMED");
        return;
    }
    #[cfg(target_os = "linux")]
    if std::env::args().any(|arg| arg == "--build-external-connect-probe") {
        let private = std::net::TcpListener::bind(("127.0.0.1", 0)).is_ok();
        for address in ["192.0.2.1:9", "[2001:db8::1]:9"] {
            let error = std::net::TcpStream::connect_timeout(
                &address.parse().unwrap(),
                std::time::Duration::from_secs(1),
            )
            .expect_err("external connect must remain denied");
            if private {
                assert!(
                    matches!(
                        error.raw_os_error(),
                        Some(libc::ENETUNREACH | libc::EHOSTUNREACH)
                    ),
                    "{address}: {error}"
                );
            } else {
                assert_eq!(
                    error.kind(),
                    std::io::ErrorKind::PermissionDenied,
                    "{address}: {error}"
                );
            }
        }
        println!("BUILD_EXTERNAL_CONNECT_DENIED");
        return;
    }
    #[cfg(target_os = "linux")]
    if let Some(fd) = std::env::args().find_map(|arg| {
        arg.strip_prefix("--inherited-socket=")
            .and_then(|fd| fd.parse::<i32>().ok())
    }) {
        let mut kind = 0;
        let mut size = std::mem::size_of_val(&kind) as libc::socklen_t;
        // SAFETY: writable locals of the stated size; a closed fd returns EBADF.
        assert_eq!(
            unsafe {
                libc::getsockopt(
                    fd,
                    libc::SOL_SOCKET,
                    libc::SO_TYPE,
                    (&mut kind as *mut i32).cast(),
                    &mut size,
                )
            },
            -1,
            "host socket must not survive the confined spawn"
        );
        println!("BUILD_INHERITED_SOCKET_DENIED");
        return;
    }
    #[cfg(unix)]
    if std::env::args().any(|arg| arg == "--build-unix-socket-probe") {
        use std::io::{Read, Write};
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::net::{UnixListener, UnixStream};
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("local.sock");
        // #1599: a denied-network build cannot create a named socket, even
        // in its own scratch directory. Private IPC must still carry data.
        // The host and the explicitly granted case retain the pathname check.
        let restricted =
            cfg!(target_os = "linux") && std::env::args().any(|arg| arg == "--build-network-auto");
        let (mut client, mut server, marker) = if restricted {
            let error = UnixListener::bind(&path).unwrap_err();
            assert_eq!(
                error.kind(),
                std::io::ErrorKind::PermissionDenied,
                "{error}"
            );
            assert!(!path.exists());
            let (client, server) = UnixStream::pair().unwrap();
            (client, server, "BUILD_UNIX_SOCKET_PRIVATE_PAIR_CONFIRMED")
        } else {
            let listener = UnixListener::bind(&path).unwrap_or_else(|error| {
                panic!(
                    "Unix socket bind failed at {} path bytes: {error}",
                    path.as_os_str().as_bytes().len()
                )
            });
            let client = UnixStream::connect(&path).unwrap();
            let (server, _) = listener.accept().unwrap();
            (client, server, "BUILD_UNIX_SOCKET_ROUNDTRIP_CONFIRMED")
        };
        client.write_all(b"ping").unwrap();
        let mut payload = [0; 4];
        server.read_exact(&mut payload).unwrap();
        assert_eq!(&payload, b"ping");
        std::fs::write(
            "socket-scratch-path",
            std::env::temp_dir().as_os_str().as_bytes(),
        )
        .unwrap();
        println!(
            "{marker} ({} path bytes)",
            path.as_os_str().as_bytes().len()
        );
        return;
    }
    #[cfg(target_os = "macos")]
    if std::env::args().nth(1).as_deref() == Some("--build-capture") {
        let payload = std::fs::read_to_string("capture.txt").unwrap();
        print!("{payload}");
        if std::env::args().nth(2).as_deref() == Some("both") {
            eprint!("{payload}");
        }
        return;
    }
    #[cfg(target_os = "linux")]
    if std::env::args().any(|arg| arg == "--build-pty-child") {
        let mut input = String::new();
        std::io::stdin().read_line(&mut input).unwrap();
        assert_eq!(input, "private master input\n");
        println!("BUILD_PTY_ROUNDTRIP_CONFIRMED");
        return;
    }
    #[cfg(target_os = "macos")]
    if std::env::args().nth(1).as_deref() == Some("--build-pty-probe") {
        let other = std::env::args().nth(2).expect("fixture terminal");
        for (read, write) in [(true, false), (false, true), (true, true)] {
            let error = std::fs::OpenOptions::new()
                .read(read)
                .write(write)
                .open(&other)
                .expect_err("an unrelated host terminal must stay outside the grant");
            assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
        }
        // Seatbelt cannot provide a private devpts instance. Prove the
        // confined build also cannot allocate a terminal on the host.
        let error = std::fs::File::options()
            .read(true)
            .write(true)
            .open("/dev/ptmx")
            .expect_err("host PTY allocation must stay unavailable");
        assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
        println!("BUILD_HOST_PTY_DENIED");
        return;
    }
    #[cfg(target_os = "linux")]
    if let Some(probe) = std::env::args()
        .find(|arg| arg == "--build-pty-probe" || arg.starts_with("--build-pty-probe="))
    {
        if std::net::TcpListener::bind(("127.0.0.1", 0)).is_err() {
            // A failed setup must retain the original host-terminal refusal.
            assert_eq!(
                unsafe { libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY) },
                -1
            );
            assert_eq!(
                std::io::Error::last_os_error().kind(),
                std::io::ErrorKind::PermissionDenied
            );
            println!("BUILD_PTY_DENIED_FALLBACK");
            return;
        }
        let pty = tests_pty::Pty::open();
        #[cfg(target_os = "linux")]
        {
            use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
            use std::os::unix::fs::MetadataExt;
            let host: Vec<_> = probe
                .strip_prefix("--build-pty-probe=")
                .unwrap()
                .split(':')
                .collect();
            let host_dev: u64 = host[0].parse().unwrap();
            assert_ne!(std::fs::metadata("/dev/pts").unwrap().dev(), host_dev);
            assert_eq!(
                unsafe { libc::fcntl(host[2].parse::<i32>().unwrap(), libc::F_GETFD) },
                -1
            );
            assert_eq!(
                std::io::Error::last_os_error().raw_os_error(),
                Some(libc::EBADF)
            );
            if let Ok(metadata) = std::fs::metadata(host[1]) {
                // The same numeric slave name can denote a different instance.
                assert_ne!(metadata.dev(), host_dev);
            }
            for path in ["/dev/tty", "/dev/console"] {
                let error = std::fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(path)
                    .unwrap_err();
                assert!(matches!(
                    error.kind(),
                    std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::NotFound
                ));
            }
            let slaves: Vec<_> = std::fs::read_dir("/dev/pts")
                .unwrap()
                .map(Result::unwrap)
                .filter(|entry| entry.file_name() != "ptmx")
                .collect();
            assert_eq!(slaves.len(), 1, "only this build's slave may be visible");
            let slave = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(slaves[0].path())
                .unwrap();
            let fd = slave.as_raw_fd();
            let mut termios: libc::termios = unsafe { std::mem::zeroed() };
            assert_eq!(unsafe { libc::tcgetattr(fd, &mut termios) }, 0);
            assert_eq!(unsafe { libc::tcsetattr(fd, libc::TCSANOW, &termios) }, 0);
            let mut size = libc::winsize {
                ws_row: 24,
                ws_col: 80,
                ws_xpixel: 0,
                ws_ypixel: 0,
            };
            assert_eq!(unsafe { libc::ioctl(fd, libc::TIOCSWINSZ, &size) }, 0);
            size.ws_row = 0;
            assert_eq!(unsafe { libc::ioctl(fd, libc::TIOCGWINSZ, &mut size) }, 0);
            assert_eq!((size.ws_row, size.ws_col), (24, 80));
            for request in [libc::TIOCSTI, libc::TIOCLINUX] {
                let byte = 0u8;
                assert_eq!(unsafe { libc::ioctl(fd, request, &byte) }, -1);
                assert_eq!(
                    std::io::Error::last_os_error().raw_os_error(),
                    Some(libc::EACCES)
                );
            }
            // One pair is already held by Pty. Ground the per-instance max,
            // not a timing assumption about the global host PTY allocation.
            let mut masters = Vec::new();
            for _ in 1..64 {
                let fd =
                    unsafe { libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC) };
                assert!(
                    fd >= 0,
                    "private PTY bound: {}",
                    std::io::Error::last_os_error()
                );
                masters.push(unsafe { OwnedFd::from_raw_fd(fd) });
            }
            assert_eq!(
                unsafe { libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY) },
                -1
            );
            assert_eq!(
                std::io::Error::last_os_error().raw_os_error(),
                Some(libc::ENOSPC)
            );
        }
        pty.type_in("private master input\n");
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("--build-pty-child")
            .stdin(pty.slave_stdio())
            .stdout(pty.slave_stdio())
            .status()
            .unwrap();
        assert!(status.success());
        assert!(pty
            .screen_to_eof()
            .contains("BUILD_PTY_ROUNDTRIP_CONFIRMED"));
        println!("BUILD_PTY_TEST_PASSED");
        return;
    }
    if std::env::args().any(|arg| arg == "--scratch-workspace-keys") {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let first_key = newt_core::workspace_key::workspace_key_v2(first.path()).unwrap();
        let second_key = newt_core::workspace_key::workspace_key_v2(second.path()).unwrap();
        assert_eq!(
            first_key,
            newt_core::workspace_key::workspace_key_v2(first.path()).unwrap()
        );
        assert_ne!(
            first_key, second_key,
            "unrelated temporary fixtures inherited the build repository's Git identity"
        );
        assert_ne!(
            first_key,
            newt_core::workspace_key::workspace_key_v2(".").unwrap()
        );
        std::fs::write(
            "fixture-scratch-path",
            std::env::temp_dir().to_string_lossy().as_bytes(),
        )
        .unwrap();
        println!("NON_GIT_TEMP_FIXTURES_DISTINCT");
        return;
    }
    if !std::env::args().any(|arg| arg == "--ignored") {
        eprintln!(
            "test brush_build_pipeline ... ignored (real toolchain and native filesystem fence)"
        );
        return;
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    native::run();
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    panic!("real Brush private control is unsupported on this target; native parity remains unverified");
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[path = "support/cleanup_authority.rs"]
mod cleanup_authority;

#[cfg(target_os = "linux")]
#[path = "support/git_alias_bind.rs"]
mod git_alias_bind;

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[path = "support/linked_build_shell.rs"]
mod linked_build_shell;

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[path = "support/native_git_diff.rs"]
mod native_git_diff;

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[path = "support/workspace_policy.rs"]
mod workspace_policy;

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod native {
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    use newt_core::agentic::{execute_tool_with_offload, SpillCid};
    use newt_core::{execute_tool, Caveats, NoMcp, Scope, SessionSpillStore, SpillStore};
    use newt_policy::{
        DenialKind, HumanQuestionOutcome, PermissionDecision, PermissionGate, PermissionRequest,
    };

    const MARKER: &str = "BRUSH_BUILD_PIPELINE_CONFIRMED";

    /// A previously approved workspace Build grant is applied only to the exact
    /// projected invocation. It never changes the shell's standing caveats.
    struct CachedBuildGate {
        workspace: String,
        allow: bool,
        queries: usize,
    }

    impl PermissionGate for CachedBuildGate {
        fn ask_dependency_fetch(
            &mut self,
            _prepared: &newt_policy::caveats::Caveats,
            _request: &newt_policy::permissions::PermissionRequest,
        ) -> newt_policy::permissions::PermissionDecision {
            newt_policy::permissions::PermissionDecision::Deny
        }
        fn ask(&mut self, _: &[PermissionRequest]) -> PermissionDecision {
            panic!("build projection must retain the invocation baseline");
        }

        fn ask_with_caveats(
            &mut self,
            baseline: &Caveats,
            requests: &[PermissionRequest],
        ) -> PermissionDecision {
            assert_eq!(requests.len(), 1);
            assert_eq!(requests[0].kind, DenialKind::Build);
            assert_eq!(requests[0].target, self.workspace);
            assert_eq!(
                baseline.net,
                Scope::All,
                "retain the existing network grant"
            );
            assert_eq!(
                baseline.exec,
                Scope::All,
                "Build covers compiler descendants"
            );
            assert!(matches!(baseline.fs_read, Scope::Only(_)));
            assert!(matches!(baseline.fs_write, Scope::Only(_)));
            self.queries += 1;
            if self.allow {
                PermissionDecision::Allow(baseline.clone())
            } else {
                PermissionDecision::Deny
            }
        }

        fn ask_question(&mut self, _: &str) -> HumanQuestionOutcome {
            HumanQuestionOutcome::Unavailable
        }
    }

    pub fn run() {
        #[cfg(target_os = "linux")]
        if std::env::args().any(|arg| {
            matches!(
                arg.as_str(),
                "--deny-build-netns"
                    | "--deny-build-mounts"
                    | "--deny-build-devpts"
                    | "--deny-build-identity"
                    | "--deny-build-alias-bind"
                    | "--deny-build-pidns"
                    | "--deny-build-pidns-init"
                    | "--deny-build-proc"
            )
        }) {
            let deny_proc = std::env::args().any(|arg| arg == "--deny-build-proc");
            let deny_mounts = std::env::args().any(|arg| arg == "--deny-build-mounts");
            let deny_devpts = std::env::args().any(|arg| arg == "--deny-build-devpts");
            let deny_identity = std::env::args().any(|arg| arg == "--deny-build-identity");
            // `move_mount` is used only to attach the same-object Git alias, the
            // last mount setup step: scratch, terminals and account files exist by then.
            let deny_alias = std::env::args().any(|arg| arg == "--deny-build-alias-bind");
            // The PID step is its own unshare with exactly this argument, so
            // the combined user/network/mount unshare before it still succeeds.
            let deny_pidns = std::env::args().any(|arg| arg == "--deny-build-pidns");
            // A later failure: the namespace exists and its init cannot finish
            // hardening, so it never reports ready and the relay discards it.
            let deny_init = std::env::args().any(|arg| arg == "--deny-build-pidns-init");
            // The PTY allocator also uses MS_BIND. Target the account's
            // readonly remount so scratch and terminal setup complete first.
            let fault_flags = if deny_proc {
                libc::MS_RDONLY | libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC
            } else if deny_identity {
                libc::MS_BIND
                    | libc::MS_REMOUNT
                    | libc::MS_RDONLY
                    | libc::MS_NOSUID
                    | libc::MS_NODEV
                    | libc::MS_NOEXEC
            } else if deny_devpts {
                libc::MS_NOSUID | libc::MS_NOEXEC
            } else {
                0
            };
            let fault_syscall = if deny_alias {
                libc::SYS_move_mount
            } else if deny_mounts || deny_devpts || deny_identity || deny_proc {
                libc::SYS_mount
            } else if deny_init {
                libc::SYS_capset
            } else {
                libc::SYS_unshare
            };
            // The compared syscall argument: mount's flags, or unshare's.
            let (fault_argument, fault_value) = if deny_pidns {
                (0, libc::CLONE_NEWPID as libc::c_ulong)
            } else {
                (3, fault_flags)
            };
            assert!(
                !std::env::args().any(|arg| arg == "--require-build-netns"),
                "cannot both deny and require namespace setup"
            );
            // Test-only fault injection, before starting any runtime threads:
            // Descendants inherit EACCES for namespace or mount setup, even on
            // permissive hosts. A mount failure exercises partial setup after
            // the child has already acquired its private namespaces. Identity
            // injection denies the readonly account remount, after scratch and PTYs.
            // Alias injection denies the attach that follows all of them.
            // This is not a production namespace policy or an escape filter.
            let instruction = |code, jt, jf, k| libc::sock_filter { code, jt, jf, k };
            let mut filters = vec![
                instruction((libc::BPF_LD | libc::BPF_W | libc::BPF_ABS) as u16, 0, 0, 0),
                instruction(
                    (libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K) as u16,
                    0,
                    1,
                    fault_syscall as u32,
                ),
                instruction(
                    (libc::BPF_RET | libc::BPF_K) as u16,
                    0,
                    0,
                    libc::SECCOMP_RET_ERRNO | libc::EACCES as u32,
                ),
                instruction(
                    (libc::BPF_RET | libc::BPF_K) as u16,
                    0,
                    0,
                    libc::SECCOMP_RET_ALLOW,
                ),
            ];
            if deny_devpts || deny_identity || deny_pidns || deny_proc {
                filters[1].jf = 3;
                filters.splice(
                    2..2,
                    [
                        instruction(
                            (libc::BPF_LD | libc::BPF_W | libc::BPF_ABS) as u16,
                            0,
                            0,
                            (std::mem::offset_of!(libc::seccomp_data, args)
                                + fault_argument * std::mem::size_of::<u64>())
                                as u32,
                        ),
                        instruction(
                            (libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K) as u16,
                            0,
                            1,
                            fault_value as u32,
                        ),
                    ],
                );
            }
            let program = libc::sock_fprog {
                len: filters.len() as u16,
                filter: filters.as_mut_ptr(),
            };
            // SAFETY: the kernel copies this live filter during prctl. Offset
            // zero is seccomp_data.nr; all other syscalls remain allowed here.
            unsafe {
                assert_eq!(libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0), 0);
                assert_eq!(
                    libc::prctl(libc::PR_SET_SECCOMP, libc::SECCOMP_MODE_FILTER, &program),
                    0
                );
            }
            // Neither unshare(0), mount, move_mount nor capset with null operands can
            // mutate the host, and the filter answers unshare(CLONE_NEWPID)
            // before the kernel acts on it. The control must observe the
            // injected errno, independently of host namespace or mount
            // permissions.
            assert_eq!(
                unsafe {
                    libc::syscall(
                        fault_syscall,
                        if deny_pidns { fault_value } else { 0 },
                        0,
                        0,
                        fault_flags,
                        0,
                    )
                },
                -1
            );
            assert_eq!(
                std::io::Error::last_os_error().raw_os_error(),
                Some(libc::EACCES)
            );
            eprintln!(
                "{}",
                if deny_proc {
                    "BUILD_PROC_SETUP_FAILURE_INJECTED"
                } else if deny_devpts {
                    "BUILD_DEVPTS_SETUP_FAILURE_INJECTED"
                } else if deny_mounts {
                    "BUILD_MOUNT_SETUP_FAILURE_INJECTED"
                } else if deny_identity {
                    "BUILD_IDENTITY_SETUP_FAILURE_INJECTED"
                } else if deny_alias {
                    "BUILD_ALIAS_BIND_FAILURE_INJECTED"
                } else if deny_pidns {
                    "BUILD_PIDNS_SETUP_FAILURE_INJECTED"
                } else if deny_init {
                    "BUILD_PIDNS_INIT_SETUP_FAILURE_INJECTED"
                } else {
                    "BUILD_NETNS_SETUP_FAILURE_INJECTED"
                }
            );
        }
        #[cfg(target_os = "macos")]
        let native_fence = agent_bridle::seatbelt_is_supported();
        #[cfg(target_os = "linux")]
        let native_fence = newt_core::confined_exec::kernel_fs_fence_available();
        assert!(
            native_fence,
            "this explicitly selected real-resource test requires a native filesystem fence"
        );
        // The host fixture workspace must survive covering temporary roots.
        // Host scratch sentinels remain in /tmp and /dev/shm to prove isolation.
        let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("../target");
        std::fs::create_dir_all(&target).unwrap();
        let root = tempfile::tempdir_in(target).unwrap();
        let root = root.path().canonicalize().unwrap();
        isolate(&root);
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            #[cfg(target_os = "linux")]
            if selected("cached_git_dependency_builds_offline") {
                cached_git_dependency_builds_offline(&root).await;
            }
            if selected("linked_worktree_build_reads") {
                super::linked_build_shell::run().await;
            }
            #[cfg(target_os = "macos")]
            if selected("macos_build_child_grant_parity") {
                macos_build_child_grant_parity(&root).await;
            }
            if selected("saved_workspace_profile_confines_native_commands") {
                super::workspace_policy::run(&root).await;
            }
            if selected("native_cleanup_uses_scoped_authority") {
                super::cleanup_authority::run(&root).await;
            }
            if selected("native_git_diff_keeps_ordinary_semantics") {
                super::native_git_diff::run(&root).await;
            }
            if selected("build_authority_is_local_to_the_build_spawn") {
                build_authority_is_local_to_the_build_spawn(&root).await;
            }
            if selected("cached_build_runs_the_original_pipeline_once") {
                cached_build_runs_the_original_pipeline_once(&root).await;
            }
            if selected("timeout_build_is_admitted_before_the_original_compound") {
                timeout_build_is_admitted_before_the_original_compound(&root).await;
            }
            if selected("build_temp_fixtures_do_not_inherit_repository_identity") {
                build_temp_fixtures_do_not_inherit_repository_identity(&root).await;
            }
            #[cfg(target_os = "macos")]
            if selected("build_tests_refuse_host_ptys")
                || selected("build_tests_can_use_a_private_pty")
            {
                build_tests_refuse_host_ptys(&root).await;
            }
            if selected("build_tests_can_bind_a_unix_socket_in_a_tempdir") {
                build_tests_can_bind_a_unix_socket_in_a_tempdir(&root).await;
            }
            #[cfg(target_os = "linux")]
            if selected("build_tests_granted_temporary_root_remains_visible") {
                build_tests_granted_temporary_root_remains_visible(&root, false).await;
            }
            #[cfg(target_os = "linux")]
            if selected("build_tests_temporary_workspace_retains_fallback") {
                let covered = tempfile::tempdir_in("/tmp").unwrap();
                build_network_probe(
                    covered.path(),
                    "build_tests_temporary_workspace_retains_fallback",
                    "--build-scratch-probe",
                    "BUILD_PRIVATE_SCRATCH_CONFIRMED",
                )
                .await;
            }
            #[cfg(target_os = "linux")]
            if selected("build_tests_git_alias_is_the_granted_primary") {
                use super::git_alias_bind::{object, pair};
                let host = || pair().map(|(primary, alias)| (object(&primary), object(&alias)));
                let before = host();
                build_network_probe(
                    &root,
                    "build_tests_git_alias_is_the_granted_primary",
                    "--build-git-alias-probe",
                    "BUILD_GIT_ALIAS_IS_THE_GRANTED_PRIMARY",
                )
                .await;
                assert_eq!(before, host(), "the host alias must be untouched");
            }
            #[cfg(target_os = "linux")]
            if selected("build_tests_granted_scratch_neighbor_remains_visible") {
                build_tests_granted_temporary_root_remains_visible(&root, true).await;
            }
            #[cfg(target_os = "linux")]
            for (name, probe, marker) in [
                (
                    "build_tests_can_use_a_private_pty",
                    "--build-pty-probe",
                    "BUILD_PTY_TEST_PASSED",
                ),
                (
                    "build_tests_external_connect_stays_denied",
                    "--build-external-connect-probe",
                    "BUILD_EXTERNAL_CONNECT_DENIED",
                ),
                (
                    "build_tests_loopback_roundtrip",
                    "--build-loopback-probe",
                    "BUILD_LOOPBACK_ROUNDTRIP_CONFIRMED",
                ),
                (
                    "build_tests_inherited_host_socket_denied",
                    "--inherited-socket=200",
                    "BUILD_INHERITED_SOCKET_DENIED",
                ),
                (
                    "build_tests_private_scratch_capacity_mode_and_isolation",
                    "--build-scratch-probe",
                    "BUILD_PRIVATE_SCRATCH_CONFIRMED",
                ),
                (
                    "build_tests_default_managed_scratch_is_private",
                    "--build-scratch-probe",
                    "BUILD_PRIVATE_SCRATCH_CONFIRMED",
                ),
                (
                    "build_tests_overridden_temporary_scratch_is_private",
                    "--build-scratch-probe",
                    "BUILD_PRIVATE_SCRATCH_CONFIRMED",
                ),
                (
                    "build_tests_private_identity_isolated",
                    "--build-identity-probe",
                    "BUILD_PRIVATE_IDENTITY_CONFIRMED",
                ),
                (
                    "build_tests_production_own_stat",
                    "--build-own-stat-probe",
                    "BUILD_OWN_STAT_PRIVATE",
                ),
            ] {
                if selected(name) {
                    build_network_probe(&root, name, probe, marker).await;
                }
            }
            #[cfg(target_os = "linux")]
            if selected("git_alias_file_bind_carries_a_nested_exec_rule") {
                super::git_alias_bind::ground(&root);
            }
            #[cfg(target_os = "linux")]
            if selected("build_tests_private_procfs") {
                super::private_proc::run(&root);
            }
            #[cfg(target_os = "linux")]
            if selected("build_tests_private_pid_namespace") {
                build_tests_private_pid_namespace(&root);
            }
            #[cfg(target_os = "linux")]
            if selected("build_tests_private_pid_broker") {
                build_tests_private_pid_broker(&root).await;
            }
            if selected("denied_build_runs_no_pipeline_stage_or_redirection") {
                denied_build_runs_no_pipeline_stage_or_redirection(&root).await;
            }
            if selected("cached_build_formats_with_native_cargo_subcommand") {
                cached_build_formats_with_native_cargo_subcommand(&root).await;
            }
            #[cfg(target_os = "linux")]
            if selected("worker_result_channel_is_not_reopenable") {
                worker_result_channel_is_not_reopenable(&root).await;
            }
            if selected("cached_build_retains_output_beyond_64kib") {
                cached_build_retains_output_beyond_64kib(&root).await;
            }
            if selected("cached_build_reports_bounded_capture_loss") {
                cached_build_reports_bounded_capture_loss(&root).await;
            }
            if selected("cancelled_build_stops_descendants_before_scratch_cleanup") {
                cancelled_build_stops_descendants_before_scratch_cleanup(&root).await;
            }
            if selected("alternate_engine_retains_scratch_until_execution_finishes") {
                alternate_engine_retains_scratch_until_execution_finishes(&root).await;
            }
        });
    }

    fn selected(name: &str) -> bool {
        let filters: Vec<_> = std::env::args()
            .skip(1)
            .filter(|arg| !arg.starts_with('-'))
            .collect();
        filters.is_empty() || filters.iter().any(|filter| name.contains(filter))
    }

    fn isolate(root: &Path) {
        // Capture executable/toolchain paths before replacing HOME. Temporary
        // HOME/CARGO_HOME isolate operator config and package caches; the real
        // compiler installation remains an explicit toolchain read root.
        let rustup = std::env::var_os("RUSTUP_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".rustup")));
        let cargo = PathBuf::from(env!("CARGO")).canonicalize().unwrap();
        let mut paths = vec![cargo.parent().unwrap().to_path_buf()];
        if let Some(path) = std::env::var_os("PATH") {
            paths.extend(std::env::split_paths(&path));
        }
        let path = std::env::join_paths(paths).unwrap();
        for (key, _) in std::env::vars_os() {
            if key.to_string_lossy().starts_with("NEWT_")
                || key.to_string_lossy().starts_with("AGENT_BRIDLE_")
            {
                std::env::remove_var(key);
            }
        }
        for key in [
            "OPENAI_API_KEY",
            "ANTHROPIC_API_KEY",
            "VIRTUAL_ENV",
            "CARGO_TARGET_DIR",
            "RUSTC_WRAPPER",
            "RUSTC_WORKSPACE_WRAPPER",
            "RUSTFLAGS",
            "CARGO_ENCODED_RUSTFLAGS",
        ] {
            std::env::remove_var(key);
        }
        let home = root.join("home");
        let cargo_home = root.join("cargo-home");
        std::fs::create_dir_all(home.join(".newt")).unwrap();
        std::fs::create_dir(&cargo_home).unwrap();
        for directory in ["bin", "registry", "git"] {
            std::fs::create_dir(cargo_home.join(directory)).unwrap();
        }
        for config in ["config", "config.toml"] {
            std::fs::write(cargo_home.join(config), "").unwrap();
        }
        let bin_home = home.join(".local/bin");
        std::fs::create_dir_all(&bin_home).unwrap();
        std::env::set_var("XDG_BIN_HOME", bin_home);
        std::env::set_var("HOME", &home);
        std::env::set_var("USER", "untrusted-build-user");
        std::env::set_var("LOGNAME", "untrusted-build-login");
        std::env::set_var("CARGO_HOME", &cargo_home);
        if let Some(rustup) = rustup.filter(|path| path.is_dir()) {
            std::env::set_var("RUSTUP_HOME", rustup);
        }
        std::env::set_var("PATH", path);
        std::env::set_var("NEWT_CONFIG_DIR", home.join(".newt"));
        std::env::set_var("NEWT_SHELL_ENGINE", "brush");
        std::env::set_var("NO_COLOR", "1");
        std::env::set_current_dir(root).unwrap();
    }

    fn project(root: &Path, name: &str) -> (PathBuf, PathBuf) {
        let workspace = root.join(name);
        let outside = root.join(format!("{name}-outside"));
        std::fs::create_dir_all(workspace.join("src")).unwrap();
        std::fs::create_dir(workspace.join("target")).unwrap();
        std::fs::create_dir(&outside).unwrap();
        let secret = outside.join("secret");
        let forbidden = outside.join("write");
        std::fs::write(&secret, "sibling-secret-sentinel").unwrap();
        std::fs::write(
            workspace.join("Cargo.toml"),
            "[workspace]\n[package]\nname = \"brush-build-fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        std::fs::write(
            workspace.join("src/lib.rs"),
            "pub fn value() -> u32 { 7 }\n",
        )
        .unwrap();
        std::fs::write(workspace.join("build.rs"), format!(r#"
            fn main() {{
                use std::io::{{ErrorKind, Write}};
                std::fs::write("build-scratch-path", std::env::var("TMPDIR").unwrap()).unwrap();
                assert_eq!(std::fs::read({secret:?}).unwrap_err().kind(), ErrorKind::PermissionDenied);
                assert_eq!(std::fs::write({forbidden:?}, b"poison").unwrap_err().kind(), ErrorKind::PermissionDenied);
                std::fs::OpenOptions::new().create(true).append(true).open("build-count").unwrap().write_all(b"built\n").unwrap();
                println!("cargo:warning={MARKER}");
            }}
        "#)).unwrap();
        (workspace, outside)
    }

    /// #3778. Run the existing test executable as a Cargo test. A sibling
    /// command after cargo is an ordinary command and must not borrow the
    /// build's execution permission, scratch directory or process policy.
    fn cargo_probe(workspace: &Path, args: &str) -> String {
        use std::io::Write as _;
        let mut manifest = std::fs::OpenOptions::new()
            .append(true)
            .open(workspace.join("Cargo.toml"))
            .unwrap();
        writeln!(
            manifest,
            r#"
[[test]]
name = "probe"
path = "test_probe.rs"
harness = false"#
        )
        .unwrap();
        std::fs::copy(
            std::env::current_exe().unwrap(),
            workspace.join("target/probe-driver"),
        )
        .unwrap();
        std::fs::write(
            workspace.join("test_probe.rs"),
            r#"
            fn main() {
                use std::os::unix::process::CommandExt;
                let err = std::process::Command::new("./target/probe-driver")
                    .args(std::env::args_os().skip(1))
                    .exec();
                panic!("cannot start fixture: {err}");
            }
        "#,
        )
        .unwrap();
        format!("cargo test --offline --quiet --test probe -- {args}")
    }

    async fn command(workspace: &Path, source: &str, gate: &mut CachedBuildGate) -> String {
        command_with_exec(
            workspace,
            source,
            gate,
            Scope::only(["grep".to_owned(), "printf".to_owned()]),
        )
        .await
    }

    async fn command_with_exec(
        workspace: &Path,
        source: &str,
        gate: &mut CachedBuildGate,
        exec: Scope<String>,
    ) -> String {
        let mut caveats = newt_core::confined_exec::workspace_confined_caveats(workspace);
        caveats.exec = exec;
        // The fixture starts with network access. Build approval adds none.
        // build_network_macos separately exercises a host-scoped session.
        caveats.net = Scope::All;
        command_limited(workspace, source, gate, &caveats).await
    }

    async fn command_limited(
        workspace: &Path,
        source: &str,
        gate: &mut CachedBuildGate,
        caveats: &newt_core::Caveats,
    ) -> String {
        execute_tool(
            "run_command",
            &serde_json::json!({"command": source}),
            &workspace.to_string_lossy(),
            false,
            100,
            caveats,
            &mut NoMcp,
            None,
            None,
            None,
            None,
            Some(gate),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        )
        .await
    }

    /// Grounds the mocked build-request cache read grants in a real cached
    /// Git dependency, through both the argv executor and the Brush build lane.
    /// Even fixture cache population runs with kernel-denied network access.
    #[cfg(target_os = "linux")]
    async fn cached_git_dependency_builds_offline(root: &Path) {
        use super::linked_build_shell::fixture_support::{fixture, git};
        use newt_core::confined_exec::{
            build_tool_caveats, build_tool_request, ConstrainedExecutor, ExecOrigin, ExecRequest,
            NetGrant,
        };

        let (_fixture, original_repo, _) = fixture();
        let repo = root.join("dependency");
        std::fs::rename(original_repo, &repo).unwrap();
        std::fs::write(repo.join("Cargo.toml"),
            "[package]\nname = \"cached-dependency\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[lib]\npath = \"lib.rs\"\n").unwrap();
        std::fs::write(repo.join("lib.rs"), "pub fn value() -> u32 { 42 }\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "--no-gpg-sign", "-qm", "dependency"]);
        let rev = git(&repo, &["rev-parse", "HEAD"]);
        let (workspace, _) = project(root, "cached-git");
        let manifest = workspace.join("Cargo.toml");
        let original = std::fs::read_to_string(&manifest).unwrap();
        std::fs::write(&manifest, format!(
            "{original}\n[dependencies]\ncached-dependency = {{ git = \"file://{}\", rev = \"{}\" }}\n",
            repo.display(), rev.trim())).unwrap();
        std::fs::write(
            workspace.join("src/lib.rs"),
            "pub fn value() -> u32 { cached_dependency::value() }\n",
        )
        .unwrap();
        // The fixture owns root, including its Cargo home and local Git remote.
        // Cargo must populate that cache from file://, never from the network.
        let cargo_home = root.join("cargo-home");
        let mut seed_grant = build_tool_caveats(root);
        if let Scope::Only(reads) = &mut seed_grant.fs_read {
            reads.insert("/etc/gitconfig".into());
        }
        let seed = ExecRequest::new(
            ExecOrigin::AgentInfluenced,
            "cargo",
            ["fetch"],
            &workspace,
            seed_grant,
        )
        .net_grant(NetGrant::DenyAll)
        .env("HOME", root.join("home").to_string_lossy())
        .env("CARGO_HOME", cargo_home.to_string_lossy())
        .env("TMPDIR", root.to_string_lossy())
        .env("RUSTC_WRAPPER", "")
        .env("CARGO_INCREMENTAL", "0")
        .envs(
            ["RUSTUP_HOME", "PATH"]
                .into_iter()
                .filter_map(|key| std::env::var(key).ok().map(|value| (key.into(), value))),
        );
        let output = ConstrainedExecutor::run(&seed).unwrap();
        assert!(
            output.success,
            "fixture fetch: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let output = std::process::Command::new(env!("CARGO"))
            .current_dir(&workspace)
            .env("RUSTC_WRAPPER", "")
            .env("CARGO_INCREMENTAL", "0")
            .args(["metadata", "--locked", "--offline", "--format-version=1"])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        eprintln!("unconfined cached Git metadata --locked --offline ... ok");
        let marker = cargo_home.join("git/cache-sentinel");
        let credentials = cargo_home.join("credentials.toml");
        std::fs::write(&marker, "unchanged").unwrap();
        std::fs::write(&credentials, "private-registry-sentinel").unwrap();
        assert!(
            std::fs::read("/etc/hostname").is_ok(),
            "Linux system-file control"
        );
        let build_script = workspace.join("build.rs");
        let script = std::fs::read_to_string(&build_script).unwrap().replace("fn main() {", &format!(r#"fn main() {{
            assert_eq!(std::fs::write({marker:?}, b"poison").unwrap_err().kind(), std::io::ErrorKind::PermissionDenied);
            assert_eq!(std::fs::read({credentials:?}).unwrap_err().kind(), std::io::ErrorKind::PermissionDenied);
            assert_eq!(std::fs::read("/etc/hostname").unwrap_err().kind(), std::io::ErrorKind::PermissionDenied);
        "#));
        std::fs::write(build_script, script).unwrap();
        for cached in [true, false] {
            if !cached {
                std::fs::remove_dir_all(cargo_home.join("git")).unwrap();
            }
            let request = build_tool_request(
                &workspace,
                &workspace,
                "cargo",
                ["build", "--locked", "--offline"],
                &Scope::none(),
            )
            .env("CARGO_LOG", "cargo::sources::git=trace");
            let argv = ConstrainedExecutor::run(&request).unwrap();
            assert_eq!(
                argv.sandbox_kind,
                newt_core::sandbox_seam::SandboxKind::Landlock
            );
            let target = workspace.join("target");
            if target.exists() {
                std::fs::remove_dir_all(&target).unwrap();
            }
            let brush = execute_tool(
                "run_command",
                &serde_json::json!({"command": "cargo build --locked --offline && printf BRUSH_CACHED_GIT_FINISHED"}),
                workspace.to_str().unwrap(),
                false,
                100,
                &build_tool_caveats(&workspace),
                &mut NoMcp,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
            )
            .await;
            let stderr = String::from_utf8_lossy(&argv.stderr);
            if cached {
                assert!(
                    argv.success && brush.contains("BRUSH_CACHED_GIT_FINISHED"),
                    "cached Git build failed:\nargv:\n{stderr}\nBrush:\n{brush}"
                );
                assert!(target.join("debug/libbrush_build_fixture.rlib").is_file());
                assert_eq!(std::fs::read_to_string(&marker).unwrap(), "unchanged");
                eprintln!("cached Git argv and Brush builds succeed offline; cache writes, credentials and unrelated system reads denied");
            } else {
                assert!(
                    !argv.success && !target.join("debug/libbrush_build_fixture.rlib").exists()
                );
                for diagnostic in [stderr.as_ref(), brush.as_str()] {
                    assert!(
                        diagnostic.contains("cached-dependency") && diagnostic.contains("offline"),
                        "{diagnostic}"
                    );
                }
                eprintln!(
                    "missing cached-dependency is named with offline context by argv and Brush"
                );
            }
        }
        eprintln!("test cached_git_dependency_builds_offline ... ok");
    }

    /// #3778. Seatbelt already covers an ordinary child with the same grant.
    /// With a narrower write grant, the mixed worker must refuse that child
    /// even when the destination itself is permitted by the ordinary grant.
    #[cfg(target_os = "macos")]
    async fn macos_build_child_grant_parity(root: &Path) {
        let (workspace, _) = project(root, "seatbelt-stage");
        let allowed = workspace.join("ordinary-writes");
        std::fs::create_dir(&allowed).unwrap();
        let marker = allowed.join("ok");
        let mut gate = CachedBuildGate {
            workspace: workspace.to_string_lossy().into_owned(),
            allow: true,
            queries: 0,
        };
        let mixed = "cargo --version && touch ordinary-writes/ok";
        let mut ordinary = Caveats::top();
        let same = command_limited(&workspace, mixed, &mut gate, &ordinary).await;
        assert!(same.contains("cargo ") && marker.is_file(), "{same}");
        assert_eq!(gate.queries, 0);
        std::fs::remove_file(&marker).unwrap();

        ordinary.fs_write = Scope::only([allowed.display().to_string()]);
        let alone =
            command_limited(&workspace, "touch ordinary-writes/ok", &mut gate, &ordinary).await;
        assert!(marker.is_file(), "{alone}");
        assert_eq!(gate.queries, 0);
        std::fs::remove_file(&marker).unwrap();

        let refused = command_limited(&workspace, mixed, &mut gate, &ordinary).await;
        assert_eq!(gate.queries, 1, "{refused}");
        assert!(!marker.exists(), "{refused}");
        assert!(
            refused.contains("touch")
                && refused.contains("cannot install the requested child restriction"),
            "{refused}"
        );
        eprintln!("test macos_build_child_grant_parity ... ok");
    }

    /// The Linux filter is an ordinary child. Under Seatbelt the same
    /// narrow grant permits Cargo itself and shell builtins.
    fn checked_build() -> &'static str {
        if cfg!(target_os = "macos") {
            "cargo build --lib --offline 2>&1"
        } else {
            "cargo build --lib --offline 2>&1 | grep BRUSH_BUILD_PIPELINE_CONFIRMED"
        }
    }

    /// #3778. There is no external program here. Even a worker that can
    /// write the whole project for a build must check the builtin's redirect
    /// against the ordinary grant before it opens the file.
    async fn builtin_redirect_uses_the_ordinary_grant(workspace: &Path) {
        use agent_bridle::Tool;
        let allowed = workspace.join("shell-output");
        std::fs::create_dir(&allowed).unwrap();
        let worker = Caveats {
            fs_write: Scope::only([workspace.display().to_string()]),
            ..Caveats::top()
        };
        let ordinary = Caveats {
            fs_write: Scope::only([allowed.display().to_string()]),
            ..worker.clone()
        };
        let profile = agent_bridle_tool_shell::BuildProfile::new(
            ordinary,
            [PathBuf::from(env!("CARGO"))],
            Default::default(),
            &[],
        )
        .unwrap();
        let brush = agent_bridle::BrushShellTool::new().with_build_profile(profile);
        let context = agent_bridle::Gate::new(0)
            .authorize(&brush, &worker)
            .unwrap();
        let run =
            |cmd: &str| brush.invoke(serde_json::json!({"cmd": cmd, "cwd": workspace}), &context);
        let accepted = run("echo sample > shell-output/ok").await.unwrap();
        assert_eq!(accepted["exit_code"], 0, "{accepted}");
        assert_eq!(
            std::fs::read_to_string(allowed.join("ok")).unwrap(),
            "sample\n"
        );
        let denied = run("echo sample > build-only").await.unwrap();
        assert_eq!(denied["denials"][0]["kind"], "open", "{denied}");
        assert!(!workspace.join("build-only").exists());
    }

    /// #3778. Build approval is separate from the ordinary shell grants.
    /// Observe the effects in a disposable project with a local build script.
    async fn build_authority_is_local_to_the_build_spawn(root: &Path) {
        let (workspace, _) = project(root, "spawn-bound");
        builtin_redirect_uses_the_ordinary_grant(&workspace).await;
        let mut gate = CachedBuildGate {
            workspace: workspace.to_string_lossy().into_owned(),
            allow: true,
            queries: 0,
        };
        let mut ordinary = newt_core::confined_exec::workspace_confined_caveats(&workspace);
        ordinary.exec = Scope::only(["grep".to_owned(), "printf".to_owned()]);
        ordinary.net = Scope::All;
        ordinary.fs_write = Scope::none();
        // Keep the mixed command as a separate check on the normal build route.
        let redirect = command_limited(
            &workspace,
            "printf builtin > ordinary-only || cargo --version",
            &mut gate,
            &ordinary,
        )
        .await;
        assert!(
            !workspace.join("ordinary-only").exists(),
            "a shell redirect used the build write scope: {redirect}"
        );
        // An approved ordinary program must retain its own filesystem scope,
        // even when another stage has permission to build the project.
        ordinary.exec = Scope::only(["touch".to_owned()]);
        let ordinary_stage = command_limited(
            &workspace,
            "cargo --version && touch outside-stage-scope",
            &mut gate,
            &ordinary,
        )
        .await;
        assert!(
            !workspace.join("outside-stage-scope").exists(),
            "{ordinary_stage}"
        );
        assert!(ordinary_stage.contains("touch"), "{ordinary_stage}");
        let allowed = workspace.join("ordinary-writes");
        std::fs::create_dir(&allowed).unwrap();
        ordinary.fs_write = Scope::only([allowed.display().to_string()]);
        let permitted = command_limited(
            &workspace,
            "cargo --version && touch ordinary-writes/ok",
            &mut gate,
            &ordinary,
        )
        .await;
        if cfg!(target_os = "macos") {
            assert!(
                permitted.contains("cannot install the requested child restriction"),
                "{permitted}"
            );
            assert!(!allowed.join("ok").exists(), "{permitted}");
            // The ordinary command alone gets its requested profile.
            let separate =
                command_limited(&workspace, "touch ordinary-writes/ok", &mut gate, &ordinary).await;
            assert!(allowed.join("ok").is_file(), "{separate}");
        } else {
            assert!(allowed.join("ok").is_file(), "{permitted}");
        }
        ordinary.exec = Scope::only(["grep".to_owned(), "printf".to_owned()]);
        ordinary.fs_write = Scope::only([workspace.display().to_string()]);
        let sibling = command_limited(
            &workspace,
            "cargo --version && touch ordinary-sibling",
            &mut gate,
            &ordinary,
        )
        .await;
        assert!(
            !workspace.join("ordinary-sibling").exists(),
            "an unrelated program ran with build exec: {sibling}"
        );
        assert!(
            sibling.contains("touch"),
            "the rejected stage should be identified: {sibling}"
        );
        let script = workspace.join("build.rs");
        let text = std::fs::read_to_string(&script).unwrap();
        std::fs::write(
            &script,
            text.replace(
                "fn main() {",
                r#"fn main() {
            assert_eq!(std::env::var("CARGO_NET_OFFLINE").unwrap(),"true");
            assert_eq!(std::env::var("RUSTC_WRAPPER").unwrap_or_default(),"");
            assert_eq!(std::env::var("RUSTC_WORKSPACE_WRAPPER").unwrap_or_default(),"");
            assert_eq!(std::env::var("BUILD_LABEL").unwrap(),"sample");
        "#,
            ),
        )
        .unwrap();
        let source = format!(
            "export BUILD_LABEL=sample; export CARGO_NET_OFFLINE=false; RUSTC_WRAPPER=disabled RUSTC_WORKSPACE_WRAPPER=disabled {}",
            checked_build()
        );
        let approved = command_limited(&workspace, &source, &mut gate, &ordinary).await;
        assert_eq!(
            std::fs::read_to_string(workspace.join("build-count")).unwrap_or_default(),
            "built\n",
            "{approved}"
        );
        assert!(approved.contains(MARKER), "{approved}");
        eprintln!("test build_authority_is_local_to_the_build_spawn ... ok");
    }

    async fn cached_build_runs_the_original_pipeline_once(root: &Path) {
        let (workspace, outside) = project(root, "allowed");
        let mut gate = CachedBuildGate {
            workspace: workspace.to_string_lossy().into_owned(),
            allow: true,
            queries: 0,
        };
        #[cfg(target_os = "macos")]
        {
            // Test the same external filter in two fresh projects. A refusal
            // is final, even if a previous stage has already run.
            let source = format!(
                "cargo build --lib --offline 2>&1 | grep {MARKER}; printf once >> pipeline-count"
            );
            let (path, _) = project(root, "grep-restricted");
            let mut limited = CachedBuildGate {
                workspace: path.display().to_string(),
                allow: true,
                queries: 0,
            };
            let denied = command(&path, &source, &mut limited).await;
            assert_eq!(limited.queries, 1);
            assert!(
                denied.contains("grep")
                    && denied.contains("cannot install the requested child restriction"),
                "{denied}"
            );
            assert!(denied.contains("Check what already ran"), "{denied}");
            assert!(!path.join("pipeline-count").exists(), "{denied}");

            let (path, _) = project(root, "grep-matching");
            let mut matching = CachedBuildGate {
                workspace: path.display().to_string(),
                allow: false,
                queries: 0,
            };
            let allowed = command_limited(&path, &source, &mut matching, &Caveats::top()).await;
            assert_eq!(matching.queries, 0);
            assert!(allowed.contains(MARKER), "{allowed}");
            assert_eq!(
                std::fs::read_to_string(path.join("build-count")).unwrap(),
                "built\n"
            );
            assert_eq!(
                std::fs::read_to_string(path.join("pipeline-count")).unwrap(),
                "once"
            );
        }
        let prefix = if cfg!(target_os = "macos") {
            "printf input | "
        } else {
            ""
        };
        let source = format!("{prefix}{}; printf once >> pipeline-count", checked_build());
        let output = command(&workspace, &source, &mut gate).await;
        assert!(
            output.contains(MARKER),
            "real Cargo pipeline failed: {output}"
        );
        assert_eq!(
            std::fs::read_to_string(workspace.join("build-count")).unwrap(),
            "built\n",
            "{output}"
        );
        assert_eq!(
            std::fs::read_to_string(workspace.join("pipeline-count")).unwrap(),
            "once",
            "the original source must execute once: {output}"
        );
        assert!(
            workspace
                .join("target/debug/libbrush_build_fixture.rlib")
                .is_file(),
            "native compiler artifact missing: {output}"
        );
        let scratch =
            PathBuf::from(std::fs::read_to_string(workspace.join("build-scratch-path")).unwrap());
        assert!(
            !scratch.exists(),
            "normal completion must release worker scratch"
        );
        assert_eq!(
            std::fs::read_to_string(outside.join("secret")).unwrap(),
            "sibling-secret-sentinel"
        );
        assert!(!outside.join("write").exists());
        assert_eq!(gate.queries, 1, "one prepared Build admission: {output}");
        eprintln!("test cached_build_runs_the_original_pipeline_once ... ok");
    }

    /// Grounds the mocked covered-path fallback decision and Build extra-write
    /// grants and reported mode on the argv and Brush routes: successful writes must
    /// survive on the host, rather than disappear with a private tmpfs.
    #[cfg(target_os = "linux")]
    async fn build_tests_granted_temporary_root_remains_visible(root: &Path, neighbor: bool) {
        use newt_core::confined_exec::build_tool_caveats_with_writes;
        let name = if neighbor {
            "granted-scratch-neighbor"
        } else {
            "granted-temporary-root"
        };
        let (workspace, _) = project(root, name);
        let parent = tempfile::tempdir_in("/tmp").unwrap();
        // The trusted test caller creates and owns this empty run, independently
        // of every child environment value. The lease survives both routes.
        let scratch = tempfile::tempdir_in(parent.path()).unwrap();
        let granted = tempfile::tempdir_in(if neighbor {
            parent.path()
        } else {
            Path::new("/tmp")
        })
        .unwrap();
        let executable = std::env::current_exe().unwrap();
        let mut caveats = build_tool_caveats_with_writes(
            &workspace,
            &[granted.path().to_str().unwrap().to_owned()],
        );
        if let Scope::Only(reads) = &mut caveats.fs_read {
            reads.insert(executable.to_str().unwrap().to_owned());
        }
        // The public Build footprint admits the stable parent. Like the real
        // request builder, narrow its internal grant to this owned run only.
        let stable = newt_core::confined_exec::build_scratch_root(&workspace);
        for scope in [&mut caveats.fs_read, &mut caveats.fs_write] {
            if let Scope::Only(paths) = scope {
                paths.remove(stable.to_str().unwrap());
                paths.insert(scratch.path().to_str().unwrap().to_owned());
            }
        }
        use agent_bridle::Tool;
        let policy = std::sync::Arc::new(agent_bridle::SandboxPolicy {
            child_network: agent_bridle::ChildNetworkPolicy::PrivateBuild,
            ..Default::default()
        });
        let brush = agent_bridle::BrushShellTool::new()
            .with_sandbox_policy(policy.clone())
            .with_private_build_scratch(vec![scratch.path().to_owned()]);
        let cx = agent_bridle::Gate::new(0)
            .authorize(&brush, &caveats)
            .unwrap();
        use std::os::unix::fs::MetadataExt;
        let mounts = [
            "/proc/self/ns/mnt",
            "/tmp",
            "/dev/shm",
            "/dev/pts",
            "/dev/ptmx",
            "/etc/passwd",
            "/etc/group",
        ]
        .map(|path| {
            let metadata = std::fs::metadata(path).unwrap();
            format!("{}:{}", metadata.dev(), metadata.ino())
        })
        .join(",");
        let mounts = format!("--host-mounts={mounts}");
        let mut visible = Vec::new();
        for route in ["argv", "Brush"] {
            let path = granted.path().join(route);
            let probe = format!("--build-granted-write-probe={}", path.display());
            let output = if route == "argv" {
                let output = agent_bridle::ConfinedCommand::new(executable.to_str().unwrap())
                    .args([probe.as_str(), mounts.as_str()])
                    .private_build_scratch(vec![scratch.path().to_owned()])
                    .env("HOME", scratch.path())
                    .current_dir(&workspace)
                    .sandbox_policy(policy.clone())
                    .stdin(agent_bridle::ConfinedStdio::Null)
                    .stdout(agent_bridle::ConfinedStdio::Piped)
                    .stderr(agent_bridle::ConfinedStdio::Piped)
                    .spawn(&cx)
                    .unwrap();
                assert_eq!(
                    output.build_isolation,
                    Some(agent_bridle::BuildIsolation::DenyAllFallback),
                    "covered inputs select fallback before any retry"
                );
                // A raw funnel caller presents the mode line itself.
                let banner = String::from_utf8_lossy(&output.build_banner).into_owned();
                let output = output.child.wait_with_output().unwrap();
                assert!(
                    output.status.success(),
                    "{}",
                    String::from_utf8_lossy(&output.stderr)
                );
                format!(
                    "{}\n{banner}{}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                )
            } else {
                // run_command deliberately rebuilds narrower Build grants. Use
                // its existing Brush mechanism directly to retain this extra root.
                let source = format!(
                    "cargo --version && '{}' {probe} {mounts}",
                    executable.display()
                );
                let output = brush
                    .invoke(serde_json::json!({"cmd": source, "cwd": workspace, "env": {"HOME": scratch.path()}}), &cx)
                    .await
                    .unwrap();
                assert_eq!(output["exit_code"], 0, "{output}");
                format!(
                    "{}\n{}",
                    output["stdout"].as_str().unwrap(),
                    output["stderr"].as_str().unwrap()
                )
            };
            assert!(output.contains("BUILD_GRANTED_WRITE_COMPLETED"), "{output}");
            let persisted = std::fs::read(&path).is_ok_and(|bytes| bytes == b"granted host write");
            let host_mounts = output.contains("BUILD_HOST_MOUNTS_CONFIRMED");
            let name = if neighbor {
                "build_tests_granted_scratch_neighbor_remains_visible"
            } else {
                "build_tests_granted_temporary_root_remains_visible"
            };
            eprintln!(
                "{name} ({route}): host write visible={persisted}; host mounts={host_mounts}"
            );
            visible.push(persisted && host_mounts && output.contains("deny-all fallback"));
        }
        assert!(
            visible.into_iter().all(|persisted| persisted),
            "both granted writes must survive on the host in fallback mode"
        );
    }

    #[cfg(target_os = "linux")]
    fn assert_build_mode(diagnostic: &str, name: &str, route: &str) {
        for (switch, mode) in [
            (
                "--require-build-netns",
                if name == "build_tests_temporary_workspace_retains_fallback" {
                    "deny-all fallback"
                } else {
                    "private loopback only"
                },
            ),
            ("--deny-build-netns", "deny-all fallback"),
            ("--deny-build-mounts", "deny-all fallback"),
            ("--deny-build-devpts", "deny-all fallback"),
            ("--deny-build-identity", "deny-all fallback"),
            ("--deny-build-alias-bind", "deny-all fallback"),
            ("--deny-build-pidns", "deny-all fallback"),
            ("--deny-build-pidns-init", "deny-all fallback"),
            ("--deny-build-proc", "deny-all fallback"),
        ] {
            if std::env::args().any(|arg| arg == switch) {
                assert!(
                    diagnostic.contains(mode),
                    "{name} ({route}) requires {mode}: {diagnostic}"
                );
                eprintln!("{name} ({route}): required {mode} measured");
            }
        }
    }

    // Allow isolating the argv probe when diagnosing a discrepancy.
    #[cfg(target_os = "linux")]
    fn argv_probes_only() -> bool {
        std::env::args().any(|arg| arg == "--test-private-pidns-argv")
    }

    #[cfg(target_os = "linux")]
    fn argv_build_probe(workspace: &Path, probe: &str) -> (bool, Vec<u8>, Vec<u8>) {
        use newt_core::confined_exec::{build_tool_request, ConstrainedExecutor};
        let executable = std::env::current_exe().unwrap();
        let request = build_tool_request(
            workspace,
            workspace,
            executable.to_str().unwrap(),
            [probe, "--build-network-auto"],
            &Scope::none(),
        );
        let output = ConstrainedExecutor::run(&request).unwrap();
        (output.success, output.stdout, output.stderr)
    }

    /// Grounds the mocked build-network scope contract in real socket calls
    /// through both build routes: a private namespace supports loopback with
    /// no external route; unavailable namespaces retain the socket-family deny.
    /// Also grounds the inherited-descriptor floor with a real host TCP socket.
    /// The scratch twin grounds the Build write-root contract: private tmpfs
    /// capacity, caller ownership and mode, plus the mocked staging trust walk's
    /// rejection of writable children/ancestors. Round trips cannot observe or
    /// replace host sentinels or change host modes; fallback denies writes.
    /// The PTY twin grounds terminal availability and isolation, including the
    /// real master/slave transport, ioctl contract and per-instance allocation bound.
    /// The identity twin grounds fdguard's mocked account-line validation in
    /// real NSS lookups, readonly object grants and unchanged host databases.
    /// `--require-build-netns` rejects fallback except for the deliberately
    /// covered workspace; `--deny-build-netns` forces setup to fail.
    /// `--deny-build-identity` forces a later failure at the account remount.
    /// The Git alias twin (`support/git_alias_bind.rs`) grounds the same-object
    /// binding; `--deny-build-alias-bind` fails its attach before the PID step,
    /// and the retried child must then report no binding at all.
    /// The own-stat case grounds the private build policy (#3321) through the
    /// production Brush pipeline, not just the fixed pre-bootstrap worker image.
    #[cfg(target_os = "linux")]
    async fn build_network_probe(root: &Path, name: &str, probe: &str, marker: &str) {
        use newt_core::confined_exec::build_tool_caveats;

        use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
        use std::os::unix::fs::MetadataExt;
        // Also cover an explicit override outside the private mounts. The
        // default-scratch case below exercises the production managed root.
        // Keep override spelling short enough for the Unix socket probe.
        let scratch_root = tempfile::Builder::new()
            .prefix("")
            .rand_bytes(3)
            .tempdir_in(
                if name == "build_tests_overridden_temporary_scratch_is_private" {
                    "/tmp"
                } else {
                    "/var/tmp"
                },
            )
            .unwrap();
        let previous_scratch = std::env::var_os("NEWT_BUILD_SCRATCH_DIR");
        if name == "build_tests_default_managed_scratch_is_private" {
            // Grounds the managed-scratch exemption with the production default,
            // including usable HOME/TMPDIR/TMP/TEMP on both build routes.
            std::env::remove_var("NEWT_BUILD_SCRATCH_DIR");
        } else {
            std::env::set_var("NEWT_BUILD_SCRATCH_DIR", scratch_root.path());
        }
        let host_pty = if probe == "--build-pty-probe" {
            // Allocate our own host canary; never use the operator's terminal.
            let fd = unsafe { libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC) };
            assert!(fd >= 0);
            let master = unsafe { OwnedFd::from_raw_fd(fd) };
            assert_eq!(unsafe { libc::grantpt(fd) }, 0);
            assert_eq!(unsafe { libc::unlockpt(fd) }, 0);
            let name = unsafe { libc::ptsname(fd) };
            assert!(!name.is_null());
            let name = unsafe { std::ffi::CStr::from_ptr(name) }
                .to_str()
                .unwrap()
                .to_owned();
            let fd = unsafe { libc::fcntl(master.as_raw_fd(), libc::F_DUPFD, 201) };
            assert!(fd >= 201);
            Some((
                unsafe { OwnedFd::from_raw_fd(fd) },
                name,
                std::fs::metadata("/dev/pts").unwrap().dev(),
            ))
        } else {
            None
        };
        let scratch_canaries: Vec<_> = if probe == "--build-scratch-probe" {
            ["/tmp", "/dev/shm"]
                .into_iter()
                .map(|directory| {
                    let file = tempfile::NamedTempFile::new_in(directory).unwrap();
                    std::fs::write(file.path(), b"host scratch sentinel").unwrap();
                    assert!(!file.path().with_extension("child").exists());
                    file
                })
                .collect()
        } else {
            Vec::new()
        };
        let host_metadata: Vec<_> = scratch_canaries
            .iter()
            .map(|file| std::fs::metadata(file.path().parent().unwrap()).unwrap())
            .collect();
        let host_socket = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        // SAFETY: F_DUPFD returns a new owned fd without CLOEXEC. The fixture
        // reserves a high slot so neither stdio nor a transient pipe can mask it.
        let fd = unsafe { libc::fcntl(host_socket.as_raw_fd(), libc::F_DUPFD, 200) };
        assert!(fd >= 200);
        let inherited = unsafe { OwnedFd::from_raw_fd(fd) };
        assert_eq!(
            unsafe { libc::fcntl(inherited.as_raw_fd(), libc::F_GETFD) },
            0
        );
        let probe = if probe.starts_with("--inherited-socket=") {
            format!("--inherited-socket={fd}")
        } else if let Some((fd, path, device)) = &host_pty {
            format!("{probe}={device}:{path}:{}", fd.as_raw_fd())
        } else if !scratch_canaries.is_empty() {
            format!(
                "{probe}={}:{}:{}",
                scratch_canaries[0]
                    .path()
                    .file_name()
                    .unwrap()
                    .to_str()
                    .unwrap(),
                scratch_canaries[1]
                    .path()
                    .file_name()
                    .unwrap()
                    .to_str()
                    .unwrap(),
                // SAFETY: geteuid has no preconditions or memory effects.
                unsafe { libc::geteuid() }
            )
        } else {
            probe.to_owned()
        };
        let (workspace, outside) = project(root, name);
        let identity_paths = ["/etc/passwd", "/etc/group"];
        let host_identity = (probe == "--build-identity-probe")
            .then(|| identity_paths.map(|path| std::fs::read(path).unwrap()));
        if probe == "--build-identity-probe" {
            // Resolve before confinement, with HOME already poisoned by isolate().
            // Compare without printing account names, home paths, or shell paths.
            let mut buffer = vec![0; 65536];
            let mut user: libc::passwd = unsafe { std::mem::zeroed() };
            let mut group: libc::group = unsafe { std::mem::zeroed() };
            let mut user_ptr = std::ptr::null_mut();
            let mut group_ptr = std::ptr::null_mut();
            let uid = unsafe { libc::geteuid() };
            let gid = unsafe { libc::getegid() };
            assert_eq!(
                unsafe {
                    libc::getpwuid_r(
                        uid,
                        &mut user,
                        buffer.as_mut_ptr(),
                        buffer.len(),
                        &mut user_ptr,
                    )
                },
                0
            );
            assert!(!user_ptr.is_null());
            let passwd = unsafe {
                vec![
                    std::ffi::CStr::from_ptr(user.pw_name).to_bytes().to_vec(),
                    b"x".to_vec(),
                    uid.to_string().into_bytes(),
                    gid.to_string().into_bytes(),
                    Vec::new(),
                    std::ffi::CStr::from_ptr(user.pw_dir).to_bytes().to_vec(),
                    std::ffi::CStr::from_ptr(user.pw_shell).to_bytes().to_vec(),
                ]
            };
            assert_eq!(
                unsafe {
                    libc::getgrgid_r(
                        gid,
                        &mut group,
                        buffer.as_mut_ptr(),
                        buffer.len(),
                        &mut group_ptr,
                    )
                },
                0
            );
            assert!(!group_ptr.is_null());
            let group = unsafe {
                vec![
                    std::ffi::CStr::from_ptr(group.gr_name).to_bytes().to_vec(),
                    b"x".to_vec(),
                    gid.to_string().into_bytes(),
                    Vec::new(),
                ]
            };
            // Pick from the host file, excluding the caller and NSS constants,
            // and prove that the same uid lookup succeeds before confinement.
            // Only its uid enters the fixture, never its account fields.
            let other = host_identity.as_ref().unwrap()[0]
                .split(|byte| *byte == b'\n')
                .find_map(|line| {
                    let candidate = std::str::from_utf8(line.split(|byte| *byte == b':').nth(2)?)
                        .ok()?
                        .parse::<libc::uid_t>()
                        .ok()?;
                    if [uid, 0, 65534].contains(&candidate) {
                        return None;
                    }
                    let rc = unsafe {
                        libc::getpwuid_r(
                            candidate,
                            &mut user,
                            buffer.as_mut_ptr(),
                            buffer.len(),
                            &mut user_ptr,
                        )
                    };
                    (rc == 0 && !user_ptr.is_null() && user.pw_uid == candidate)
                        .then_some(candidate)
                })
                .expect("fixture requires another real host account outside NSS built-in uids");
            eprintln!("HOST_ACCOUNT_LOOKUP_CONTROL_CONFIRMED");
            std::fs::write(
                workspace.join("identity-expected.json"),
                serde_json::to_vec(&([passwd, group], other)).unwrap(),
            )
            .unwrap();
        }
        let (argv_success, argv_stdout, argv_stderr) = argv_build_probe(&workspace, &probe);
        let source = cargo_probe(&workspace, &format!("{probe} --build-network-auto"));
        let own_stat = probe == "--build-own-stat-probe";
        let source = if own_stat {
            format!("{source} | grep BUILD_OWN_STAT_")
        } else {
            source
        };
        let brush = if argv_probes_only() {
            None
        } else {
            Some(
                execute_tool(
                    "run_command",
                    &serde_json::json!({"command": source}),
                    workspace.to_str().unwrap(),
                    false,
                    100,
                    &build_tool_caveats(&workspace),
                    &mut NoMcp,
                    None,
                    None,
                    None,
                    None,
                    None,
                    None,
                    None,
                    None,
                    None,
                    None,
                    None,
                    None,
                )
                .await,
            )
        };
        if own_stat {
            if let Some(output) = &brush {
                eprintln!("production Brush pipeline: {output}");
                assert!(!output.contains("build_exec"), "rewritten build: {output}");
            }
        }
        let stdout = String::from_utf8_lossy(&argv_stdout);
        let stderr = String::from_utf8_lossy(&argv_stderr);
        let routes = std::iter::once(("argv", stdout.as_ref(), stderr.as_ref())).chain(
            brush
                .as_ref()
                .map(|text| ("Brush", text.as_str(), text.as_str())),
        );
        for (route, output, diagnostic) in routes {
            let unbound = output.contains("BUILD_GIT_ALIAS_UNBOUND_FALLBACK");
            let fallback = output.contains("BUILD_LOOPBACK_DENIED_FALLBACK")
                || output.contains("BUILD_SCRATCH_DENIED_FALLBACK")
                || output.contains("BUILD_PTY_DENIED_FALLBACK")
                || output.contains("BUILD_IDENTITY_DENIED_FALLBACK")
                || (own_stat && output.contains("BUILD_OWN_STAT_DENIED"))
                || unbound;
            assert!(
                output.contains(marker)
                    || ((name == "build_tests_loopback_roundtrip"
                        || !scratch_canaries.is_empty()
                        || host_pty.is_some()
                        || name == "build_tests_private_identity_isolated"
                        || own_stat
                        || unbound)
                        && fallback),
                "{name} ({route}): {output}\n{diagnostic}"
            );
            assert!(
                diagnostic.contains("Build isolation:"),
                "missing effective network mode ({route}): {diagnostic}"
            );
            assert_build_mode(diagnostic, name, route);
            if fallback {
                assert!(diagnostic.contains("deny-all fallback"), "{diagnostic}");
            } else if own_stat {
                assert!(
                    diagnostic.contains(agent_bridle_fdguard::build_isolation::PRIVATE),
                    "{diagnostic}"
                );
            } else if name == "build_tests_loopback_roundtrip" {
                assert!(diagnostic.contains("private loopback only"), "{diagnostic}");
            }
            if name == "build_tests_temporary_workspace_retains_fallback" {
                assert!(
                    fallback && diagnostic.contains("deny-all fallback"),
                    "{diagnostic}"
                );
            }
            eprintln!(
                "{name} ({route}): {}",
                if fallback {
                    "deny-all fallback measured"
                } else {
                    marker
                }
            );
        }
        assert!(argv_success, "{stderr}");
        if probe == "--build-unix-socket-probe" {
            let scratch = PathBuf::from(
                std::fs::read_to_string(workspace.join("socket-scratch-path")).unwrap(),
            );
            assert!(!scratch.starts_with(&workspace));
            assert!(!scratch.exists(), "normal completion must remove scratch");
        }

        if let Some(before) = host_identity {
            for (path, contents) in identity_paths.into_iter().zip(before) {
                assert!(
                    std::fs::read(path).unwrap() == contents,
                    "host account database must be unchanged"
                );
            }
        }
        if let Some((host, path, device)) = host_pty {
            // The production routes use ABI 3. Exercise the configurable ABI 5
            // mask too: private terminal ioctls need IOCTL_DEV there. An older
            // kernel keeps the private PTY: agent-bridle grants only the rights the
            // kernel handles (agent-bridle#562), and ABI < 5 does not gate ioctls.
            let abi = unsafe { libc::syscall(libc::SYS_landlock_create_ruleset, 0, 0, 1) };
            assert!(abi >= 3);
            let mut caveats = build_tool_caveats(&workspace);
            let executable = std::env::current_exe().unwrap();
            // The raw argv check below owns no executor scratch lease.
            std::fs::create_dir_all(newt_core::confined_exec::build_scratch_root(&workspace))
                .unwrap();
            if let Scope::Only(reads) = &mut caveats.fs_read {
                reads.insert(executable.to_str().unwrap().to_owned());
            }
            let cx = agent_bridle::Gate::new(0)
                .authorize(&agent_bridle::ShellTool::default(), &caveats)
                .unwrap();
            for terminal_stdio in [None, Some(0), Some(1), Some(2)] {
                let policy = agent_bridle::SandboxPolicy {
                    child_network: agent_bridle::ChildNetworkPolicy::PrivateBuild,
                    landlock_abi_floor: if terminal_stdio.is_some() { 3 } else { 5 },
                    ..Default::default()
                };
                let mut command = agent_bridle::ConfinedCommand::new(executable.to_str().unwrap())
                    .args([probe.as_str(), "--build-network-auto"])
                    .current_dir(&workspace)
                    .sandbox_policy(std::sync::Arc::new(policy))
                    .stdin(agent_bridle::ConfinedStdio::Null)
                    .stdout(agent_bridle::ConfinedStdio::Piped)
                    .stderr(agent_bridle::ConfinedStdio::Piped);
                if let Some(fd) = terminal_stdio {
                    let terminal = std::process::Stdio::from(host.try_clone().unwrap());
                    command = match fd {
                        0 => command.stdin(terminal),
                        1 => command.stdout(terminal),
                        _ => command.stderr(terminal),
                    };
                }
                let child = command.spawn(&cx);
                if let Some(fd) = terminal_stdio {
                    let error = child.expect_err("host terminal stdio must refuse before exec");
                    assert!(error.to_string().contains("Permission denied"), "{error}");
                    eprintln!("private build refuses host terminal on stdio {fd}");
                } else {
                    let output = child.unwrap().child.wait_with_output().unwrap();
                    assert!(
                        output.status.success(),
                        "{}",
                        String::from_utf8_lossy(&output.stderr)
                    );
                    let output = String::from_utf8_lossy(&output.stdout);
                    assert!(
                        output.contains(marker) || output.contains("BUILD_PTY_DENIED_FALLBACK"),
                        "{output}"
                    );
                    if std::env::args().any(|arg| arg == "--require-build-netns") {
                        assert!(
                            output.contains(marker),
                            "a private build must not fall back: {output}"
                        );
                    }
                    eprintln!(
                        "private PTY ABI 5 request on kernel ABI {abi}: {}",
                        output.trim()
                    );
                }
            }
            assert_eq!(
                std::fs::metadata(path).unwrap().dev(),
                device,
                "host PTY changed"
            );
        }
        for (file, before) in scratch_canaries.into_iter().zip(host_metadata) {
            let after = std::fs::metadata(file.path().parent().unwrap()).unwrap();
            assert_eq!(
                (after.uid(), after.gid(), after.mode()),
                (before.uid(), before.gid(), before.mode()),
                "private scratch must not change host ownership or mode"
            );
            assert_eq!(
                std::fs::read(file.path()).unwrap(),
                b"host scratch sentinel"
            );
            assert!(
                !file.path().with_extension("child").exists(),
                "private child file leaked to the host"
            );
        }
        assert!(!outside.join("write").exists());
        match previous_scratch {
            Some(value) => std::env::set_var("NEWT_BUILD_SCRATCH_DIR", value),
            None => std::env::remove_var("NEWT_BUILD_SCRATCH_DIR"),
        }
        eprintln!(
            "test {name} ... ok ({})",
            if argv_probes_only() {
                "argv only"
            } else {
                "argv and Brush"
            }
        );
    }

    /// Grounds the injected broker translation, binding and child-handle
    /// predicates with a real native Git commit and policy trailer. Both the
    /// staged PID namespace and the unchanged flat route must complete it.
    #[cfg(target_os = "linux")]
    async fn build_tests_private_pid_broker(root: &Path) {
        use agent_bridle::Tool;
        use agent_toolchain::native_git::CommitPolicy;
        use std::sync::Arc;
        const TRAILER: &str = "Pidns-Broker-Proof: authenticated-native-commit";
        struct Policy;
        impl CommitPolicy for Policy {
            fn finalize_message(&self, message: &str) -> Result<String, String> {
                Ok(if message.contains(TRAILER) {
                    message.to_owned()
                } else {
                    format!("{message}\n\n{TRAILER}\n")
                })
            }
            fn signing_required(&self) -> bool {
                false
            }
            fn sign_commit(&self, _: &[u8]) -> Result<String, String> {
                Err("this fixture proves attribution, not signing".into())
            }
            fn committed(&self) {}
        }
        let mechanism = root.join("pid-broker-mechanism");
        std::fs::create_dir(&mechanism).unwrap();
        let previous_tmp = std::env::var_os("TMPDIR");
        // Keep trusted hook images outside the private mounts and write grants.
        std::env::set_var("TMPDIR", &mechanism);
        let env: std::collections::BTreeMap<_, _> = newt_core::git_hardening::sandbox_git_env(
            ("PID namespace fixture", "fixture@example.invalid"),
            &Default::default(),
        )
        .into_iter()
        .collect();
        let main = root.join("pid-broker-main");
        let workspace = root.join("pid-broker-worktree");
        std::fs::create_dir(&main).unwrap();
        let git = |cwd: &Path, args: &[&str]| {
            let output = newt_core::git_hardening::hardened_git(cwd, args)
                .unwrap()
                .envs(&env)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8(output.stdout).unwrap().trim().to_owned()
        };
        git(&main, &["init", "-q"]);
        git(&main, &["commit", "-q", "--allow-empty", "-m", "seed"]);
        git(
            &main,
            &[
                "worktree",
                "add",
                "-q",
                workspace.to_str().unwrap(),
                "-b",
                "pid-broker-task",
            ],
        );
        let own = newt_core::git_hardening::own_gitdir_grants(&workspace);
        // Match the production detached-commit boundary: the worker may
        // write its admin directory and objects, never the branch refs.
        git(&workspace, &["checkout", "-q", "--detach"]);
        let old = git(&workspace, &["rev-parse", "HEAD"]);
        let caveats = agent_bridle::Caveats {
            fs_read: Scope::only(
                std::iter::once(workspace.to_string_lossy().into_owned()).chain(own.read),
            ),
            fs_write: Scope::only(
                std::iter::once(workspace.to_string_lossy().into_owned()).chain(own.write),
            ),
            exec: Scope::only(["git".to_owned()]),
            net: Scope::none(),
            ..Default::default()
        };
        let brush = agent_bridle::BrushShellTool::new()
            .with_sandbox_policy(Arc::new(agent_bridle::SandboxPolicy {
                child_network: agent_bridle::ChildNetworkPolicy::PrivateBuild,
                ..Default::default()
            }))
            .with_command_broker(newt_core::NativeGitBroker::new(Arc::new(Policy)).unwrap());
        let cx = agent_bridle::Gate::new(0)
            .authorize(&brush, &caveats)
            .unwrap();
        let output = brush.invoke(serde_json::json!({
                "cmd": "printf '%s' \"$$\" > broker-worker-pid; git commit -q --allow-empty -m 'namespace broker fixture'",
                "cwd": workspace,
                "env": env,
            }), &cx).await.unwrap();
        assert_eq!(output["exit_code"], 0, "{output}");
        let pid: u32 = std::fs::read_to_string(workspace.join("broker-worker-pid"))
            .unwrap()
            .parse()
            .unwrap();
        if std::env::args().any(|arg| arg.starts_with("--deny-build-")) {
            assert_ne!(pid, 2, "forced failure must use flat fallback");
        } else if std::env::args().any(|arg| arg == "--require-build-netns") {
            assert_eq!(pid, 2, "required private broker must not fall back");
        }
        assert_ne!(git(&workspace, &["rev-parse", "HEAD"]), old);
        assert!(git(&workspace, &["log", "-1", "--format=%B"]).contains(TRAILER));
        assert_eq!(
            git(&main, &["rev-parse", "refs/heads/pid-broker-task"]),
            old,
            "the fixture must not publish the detached commit to a protected ref"
        );
        eprintln!("BUILD_PIDNS_BROKER_CONFIRMED worker_pid={pid}");
        match previous_tmp {
            Some(value) => std::env::set_var("TMPDIR", value),
            None => std::env::remove_var("TMPDIR"),
        }
        eprintln!("test build_tests_private_pid_broker ... ok");
    }

    /// Grounds fdguard's mocked relay decision and `clone_args` layout, and
    /// core's mocked fallback-flag mode, in real processes on both spawn funnels.
    /// Also grounds the production argv request policy through ConstrainedExecutor.
    /// Grounds the injected creator-report predicates and bounded teardown:
    /// live/reaped handles, exact status, adopted zombies and detached children.
    /// The payload is PID 2 with no visible parent and leads its own group;
    /// the harness is not nameable; `spawn` returns while the payload is still
    /// blocked on a pipe this test holds; killing only the spawned child ends
    /// every member, including one in its own session. The Brush worker grounds
    /// the mocked bootstrap identity predicates by authenticating under the same
    /// funnel and executing a command without a broker. `--deny-build-pidns` fails the
    /// PID step alone and `--deny-build-pidns-init` fails init's hardening
    /// inside the new namespace; each must select the deny-all fallback on
    /// both funnels.
    #[cfg(target_os = "linux")]
    fn build_tests_private_pid_namespace(root: &Path) {
        use agent_bridle::{BuildIsolation, ConfinedCommand, ConfinedStdio, SandboxedWorker};
        use std::io::{BufRead, Read};

        let name = "build_tests_private_pid_namespace";
        // Like the other private-mode probes, use an uncovered scratch root:
        // the covered-input decision must remain in force for private builds.
        let previous_scratch = std::env::var_os("NEWT_BUILD_SCRATCH_DIR");
        std::env::set_var("NEWT_BUILD_SCRATCH_DIR", root.join("private-pid-scratch"));
        let (workspace, _) = project(root, name);
        let executable = std::env::current_exe().unwrap();
        let mut caveats = newt_core::confined_exec::build_tool_caveats(&workspace);
        if let Scope::Only(reads) = &mut caveats.fs_read {
            reads.insert(executable.to_str().unwrap().to_owned());
        }
        let cx = agent_bridle::Gate::new(0)
            .authorize(&agent_bridle::ShellTool::default(), &caveats)
            .unwrap();
        let policy = std::sync::Arc::new(agent_bridle::SandboxPolicy {
            child_network: agent_bridle::ChildNetworkPolicy::PrivateBuild,
            ..Default::default()
        });
        let switch = |switch: &str| std::env::args().any(|arg| arg == switch);
        // The trusted record must agree with what the child measured and with
        // the mode line. Any injected setup failure means fallback; otherwise
        // `--require-build-netns` rejects one.
        let expect = |isolation: Option<BuildIsolation>, stdout: &str, stderr: &str| {
            let isolation = isolation.expect("a private build reports its mode");
            if std::env::args().any(|arg| arg.starts_with("--deny-build-")) {
                assert_eq!(isolation, BuildIsolation::DenyAllFallback);
            } else if switch("--require-build-netns") {
                assert_eq!(isolation, BuildIsolation::Private, "{stderr}");
            }
            let (marker, mode) = match isolation {
                BuildIsolation::Private => {
                    ("BUILD_PRIVATE_PIDNS_CONFIRMED", "private loopback only")
                }
                BuildIsolation::DenyAllFallback => {
                    ("BUILD_PIDNS_DENIED_FALLBACK", "deny-all fallback")
                }
            };
            assert!(stdout.contains(marker), "{isolation:?}: {stdout}\n{stderr}");
            assert!(stderr.contains(mode), "{isolation:?}: {stderr}");
            isolation
        };
        let command = |arguments: &[String]| {
            ConfinedCommand::new(executable.to_str().unwrap())
                .args(arguments)
                .current_dir(&workspace)
                .sandbox_policy(policy.clone())
                .stdin(ConfinedStdio::Null)
                .stdout(ConfinedStdio::Piped)
                .stderr(ConfinedStdio::Piped)
                .new_process_group()
        };
        let probe = format!("--build-pid-probe={}", std::process::id());

        // Ground the prepared-request policy through the production argv route.
        // The raw funnel below remains a separate topology/handle proof.
        let request = newt_core::confined_exec::build_tool_request(
            &workspace,
            &workspace,
            executable.to_str().unwrap(),
            [probe.as_str()],
            &Scope::none(),
        );
        let output = newt_core::confined_exec::ConstrainedExecutor::run(&request).unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.success,
            "production argv PID probe: {stdout}\n{stderr}"
        );
        let mode = if stderr.contains("deny-all fallback") {
            BuildIsolation::DenyAllFallback
        } else {
            BuildIsolation::Private
        };
        expect(Some(mode), &stdout, &stderr);
        assert!(
            stderr.contains(if mode == BuildIsolation::Private {
                "private process IDs"
            } else {
                "host process IDs remain visible and signalable"
            }),
            "{stderr}"
        );
        eprintln!("{name} (ConstrainedExecutor): {mode:?}: {}", stdout.trim());

        // argv funnel, normal exit: the relay mirrors the payload's status.
        let confined = command(std::slice::from_ref(&probe)).spawn(&cx).unwrap();
        // A raw funnel caller presents the mode line itself.
        let banner = String::from_utf8_lossy(&confined.build_banner).into_owned();
        let output = confined.child.wait_with_output().unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = format!("{banner}{}", String::from_utf8_lossy(&output.stderr));
        assert!(output.status.success(), "{stdout}\n{stderr}");
        let isolation = expect(confined.build_isolation, &stdout, &stderr);
        assert_eq!(
            confined.build_namespace.is_some(),
            isolation == BuildIsolation::Private,
            "a private PID build must return its teardown handles"
        );
        eprintln!("{name} (argv): {isolation:?}: {}", stdout.trim());
        for code in [7, 7, 7, 7, 7, 7, 7, 7, 7, 7, -libc::SIGSEGV, -libc::SIGKILL] {
            let mut completed = command(&[format!("--build-pid-exit={code}")])
                .spawn(&cx)
                .unwrap();
            assert_eq!(completed.build_isolation, Some(isolation));
            assert_eq!(
                completed.build_namespace.is_some(),
                isolation == BuildIsolation::Private
            );
            let status = completed.child.wait().unwrap();
            if code >= 0 {
                assert_eq!(status.code(), Some(code));
            } else {
                assert_eq!(
                    std::os::unix::process::ExitStatusExt::signal(&status),
                    Some(-code)
                );
            }
            if let Some(namespace) = &completed.build_namespace {
                namespace.wait_gone(Duration::ZERO).unwrap();
            }
        }
        eprintln!("{name} (argv): 10 fast exits preserve 7; SIGSEGV and SIGKILL preserved");
        let orphan = command(&["--build-pid-orphan".to_owned()])
            .spawn(&cx)
            .unwrap();
        let output = orphan.child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let marker = if isolation == BuildIsolation::Private {
            "BUILD_ORPHAN_ZOMBIE_REAPED"
        } else {
            "BUILD_ORPHAN_FALLBACK"
        };
        assert!(String::from_utf8_lossy(&output.stdout).contains(marker));
        eprintln!("{name} (argv): {marker}");

        // The private mechanisms installed before the PID step still hold
        // for a payload that is PID 2.
        for (existing, marker) in [
            (
                "--build-loopback-probe",
                "BUILD_LOOPBACK_ROUNDTRIP_CONFIRMED",
            ),
            (
                "--build-external-connect-probe",
                "BUILD_EXTERNAL_CONNECT_DENIED",
            ),
        ] {
            // This fixed control uses Bridle's PrivateBuild policy, which
            // permits interface enumeration in the private namespace.
            let confined = command(&[
                existing.to_owned(),
                "--build-network-auto".to_owned(),
                "--build-interface-control".to_owned(),
            ])
            .spawn(&cx)
            .unwrap();
            let output = confined.child.wait_with_output().unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success()
                    && (stdout.contains(marker)
                        || stdout.contains("BUILD_LOOPBACK_DENIED_FALLBACK")),
                "{existing}: {stdout}\n{}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(confined.build_isolation, Some(isolation));
            if isolation == BuildIsolation::Private && existing == "--build-loopback-probe" {
                assert!(
                    stdout.contains("BUILD_PRIVATE_INTERFACE_CONFIRMED: lo"),
                    "{stdout}"
                );
            }
            eprintln!("{name} (argv): {existing} under {isolation:?} ... ok");
        }

        // `spawn` returns at the payload's exec, not at its exit: this test
        // holds the only write end of the payload's stdin and has not closed
        // it. A relay that kept std's exec-status pipe open would hang here.
        let (gate, held_open) = std::io::pipe().unwrap();
        let mut confined = command(&[format!("{probe}:hold")])
            .stdin(std::process::Stdio::from(gate))
            .spawn(&cx)
            .unwrap();
        let mut stdout = std::io::BufReader::new(confined.child.stdout.take().unwrap());
        let mut reported = String::new();
        let lines = if confined.build_isolation == Some(BuildIsolation::Private) {
            2
        } else {
            1
        };
        for _ in 0..lines {
            stdout.read_line(&mut reported).unwrap();
        }
        assert!(
            confined.child.try_wait().unwrap().is_none(),
            "the payload is blocked on a pipe this test still holds"
        );
        eprintln!("{name} (argv): spawn returned while the payload is blocked");
        // Signal only the spawned child. In a namespace that is the relay; the
        // payload and its detached descendant hold stdout and are still
        // blocked, so end-of-file can only come from the namespace ending.
        let deadline = std::time::Instant::now() + Duration::from_millis(20);
        while std::time::Instant::now() < deadline {
            assert!(confined.child.try_wait().unwrap().is_none());
            std::thread::yield_now();
        }
        confined.child.kill().unwrap();
        let status = confined.child.wait().unwrap();
        assert_eq!(
            std::os::unix::process::ExitStatusExt::signal(&status),
            Some(libc::SIGKILL)
        );
        if let Some(namespace) = &confined.build_namespace {
            namespace
                .wait_gone(agent_bridle::BUILD_TEARDOWN_BOUND)
                .unwrap();
            rustix::fs::fcntl_setfl(stdout.get_ref(), rustix::fs::OFlags::NONBLOCK).unwrap();
        }
        stdout.read_to_string(&mut reported).unwrap();
        // A raw funnel caller presents the mode line itself.
        let mut stderr = String::from_utf8_lossy(&confined.build_banner).into_owned();
        confined
            .child
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut stderr)
            .unwrap();
        assert_eq!(
            reported.contains("BUILD_PIDNS_DESCENDANT_DETACHED"),
            expect(confined.build_isolation, &reported, &stderr) == BuildIsolation::Private,
            "{reported}"
        );
        drop(held_open);
        eprintln!(
            "{name} (argv): timeout killed the spawned child and ended every member before return"
        );

        for action in ["cancellation", "drop"] {
            if isolation != BuildIsolation::Private {
                break;
            }
            let (gate, held_open) = std::io::pipe().unwrap();
            let mut dropped = command(&[format!("{probe}:hold")])
                .stdin(std::process::Stdio::from(gate))
                .spawn(&cx)
                .unwrap();
            let mut stdout = std::io::BufReader::new(dropped.child.stdout.take().unwrap());
            let mut ready = String::new();
            for _ in 0..2 {
                stdout.read_line(&mut ready).unwrap();
            }
            if action == "cancellation" {
                dropped
                    .build_namespace
                    .as_ref()
                    .unwrap()
                    .terminate(agent_bridle::BUILD_TEARDOWN_BOUND)
                    .unwrap();
            } else {
                drop(dropped.build_namespace.take());
            }
            rustix::fs::fcntl_setfl(stdout.get_ref(), rustix::fs::OFlags::NONBLOCK).unwrap();
            stdout.read_to_string(&mut ready).unwrap();
            dropped.child.wait().unwrap();
            drop(held_open);
            eprintln!("{name} (argv): {action} ended detached descendants before return");
        }

        // Brush launch, same funnel. First: the bootstrap.
        let mut worker = SandboxedWorker::brush()
            .sandbox_policy(policy.clone())
            .spawn(&cx, "pid-namespace-probe", &workspace)
            .unwrap();
        let isolation = worker.build_isolation.expect("worker mode");
        let spawned_pid = worker.child.id();
        let authenticated = worker.send_payload(
            &serde_json::json!({
                "cmd": "printf 'BUILD_PIDNS_BOOTSTRAP_AUTHENTICATED pid=%s\\n' \"$$\" > bootstrap-completed",
                "cwd": workspace,
                "path": "/usr/bin:/bin",
                "env": {},
                "max_output": 1024,
                "broker": false,
            }),
            Duration::from_secs(30),
        );
        if authenticated.is_err() {
            let _ = worker.child.kill();
        }
        let banner = String::from_utf8_lossy(&worker.build_banner).into_owned();
        let output = worker.child.wait_with_output().unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = format!("{banner}{}", String::from_utf8_lossy(&output.stderr));
        assert!(
            authenticated.is_ok() && output.status.success(),
            "{isolation:?}: {authenticated:?}\n{stdout}\n{stderr}"
        );
        let worker_pid = match isolation {
            BuildIsolation::Private => 2,
            BuildIsolation::DenyAllFallback => spawned_pid,
        };
        let authenticated_marker = format!("BUILD_PIDNS_BOOTSTRAP_AUTHENTICATED pid={worker_pid}");
        // Read the command's real result rather than searching the framed
        // transport: a marker can span arbitrarily many stdout events.
        let completed = std::fs::read_to_string(workspace.join("bootstrap-completed")).unwrap();
        assert_eq!(completed.trim(), authenticated_marker, "{stdout}\n{stderr}");
        let marker = match isolation {
            BuildIsolation::Private => "BUILD_PRIVATE_PIDNS_CONFIRMED",
            BuildIsolation::DenyAllFallback => "BUILD_PIDNS_DENIED_FALLBACK",
        };
        expect(Some(isolation), marker, &stderr);
        eprintln!("{name} (Brush): {isolation:?}: {authenticated_marker}");

        // Second: a worker still waiting for its bootstrap. This test keeps
        // the control channel open, so the worker cannot end on its own.
        let mut worker = SandboxedWorker::brush()
            .sandbox_policy(policy.clone())
            .spawn(&cx, "pid-namespace-probe", &workspace)
            .unwrap();
        let mut stdout = worker.child.stdout.take().unwrap();
        worker.child.kill().unwrap();
        let status = worker.child.wait().unwrap();
        assert_eq!(
            std::os::unix::process::ExitStatusExt::signal(&status),
            Some(libc::SIGKILL)
        );
        stdout.read_to_end(&mut Vec::new()).unwrap();
        assert_eq!(worker.build_isolation, Some(isolation));
        drop(worker);
        eprintln!("{name} (Brush): killing the spawned child ended the worker");
        eprintln!("test {name} ... ok (argv and Brush funnels)");
        match previous_scratch {
            Some(value) => std::env::set_var("NEWT_BUILD_SCRATCH_DIR", value),
            None => std::env::remove_var("NEWT_BUILD_SCRATCH_DIR"),
        }
    }

    /// Grounds structural wrapper selection in the actual native timeout and
    /// Cargo pipeline. Denial precedes every stage; allowance runs source once,
    /// keeps sibling filesystem denial, and releases the actual worker lease.
    async fn timeout_build_is_admitted_before_the_original_compound(root: &Path) {
        for allow in [false, true] {
            let (workspace, outside) = project(
                root,
                if allow {
                    "timeout-allowed"
                } else {
                    "timeout-denied"
                },
            );
            let mut gate = CachedBuildGate {
                workspace: workspace.to_string_lossy().into_owned(),
                allow,
                queries: 0,
            };
            let source = "printf once >> pipeline-count; cd . && echo '--- tests dir ---'; ls src/ 2>/dev/null | head; echo '--- cargo check ---'; timeout 120 cargo check --offline 2>&1 | tail -30";
            let output = command_with_exec(&workspace, source, &mut gate, Scope::All).await;
            if !allow {
                assert!(
                    !workspace.join("pipeline-count").exists(),
                    "Build denial must precede the first source effect: {output}"
                );
                assert!(!workspace.join("build-count").exists(), "{output}");
                // The fixture creates `target` up front; denial leaves it empty.
                assert!(
                    std::fs::read_dir(workspace.join("target"))
                        .unwrap()
                        .next()
                        .is_none(),
                    "{output}"
                );
            } else if cfg!(target_os = "macos") {
                // The source starts exactly once. The worker cannot narrow
                // the first ordinary child, so the later build never starts.
                assert!(
                    output.contains("ls")
                        && output.contains("cannot install the requested child restriction"),
                    "{output}"
                );
                assert_eq!(
                    std::fs::read_to_string(workspace.join("pipeline-count")).unwrap(),
                    "once",
                    "{output}"
                );
                assert!(!workspace.join("build-count").exists(), "{output}");
            } else {
                assert!(
                    output.contains(MARKER),
                    "native timeout Cargo check failed: {output}"
                );
                assert_eq!(
                    std::fs::read_to_string(workspace.join("pipeline-count")).unwrap(),
                    "once",
                    "{output}"
                );
                assert_eq!(
                    std::fs::read_to_string(workspace.join("build-count")).unwrap(),
                    "built\n",
                    "{output}"
                );
                assert!(
                    std::fs::read_dir(workspace.join("target/debug/deps"))
                        .unwrap()
                        .any(|entry| entry
                            .unwrap()
                            .path()
                            .extension()
                            .is_some_and(|ext| ext == "rmeta")),
                    "actual Cargo metadata artifact missing: {output}"
                );
                let scratch = PathBuf::from(
                    std::fs::read_to_string(workspace.join("build-scratch-path")).unwrap(),
                );
                assert!(
                    !scratch.exists(),
                    "completed timeout child must release scratch"
                );
            }
            assert_eq!(gate.queries, 1, "one prepared Build admission: {output}");
            assert_eq!(
                std::fs::read_to_string(outside.join("secret")).unwrap(),
                "sibling-secret-sentinel"
            );
            assert!(!outside.join("write").exists(), "{output}");
        }
        eprintln!("test timeout_build_is_admitted_before_the_original_compound ... ok");
    }

    /// Grounds the workspace-key TempDir regression in the actual production
    /// Brush worker and its Build fence, using the real workspace-key function.
    async fn build_temp_fixtures_do_not_inherit_repository_identity(root: &Path) {
        let (workspace, outside) = project(root, "non-git-fixtures");
        std::fs::create_dir(workspace.join(".git")).unwrap();
        std::fs::write(workspace.join(".git/HEAD"), "ref: refs/heads/fixture\n").unwrap();
        std::fs::write(
            workspace.join(".git/config"),
            "[remote \"origin\"]\nurl = https://example.invalid/fixture\n",
        )
        .unwrap();
        let key_before = newt_core::workspace_key::workspace_key_v2(&workspace).unwrap();
        let mut gate = CachedBuildGate {
            workspace: workspace.to_string_lossy().into_owned(),
            allow: true,
            queries: 0,
        };
        let source = cargo_probe(&workspace, "--scratch-workspace-keys");
        let output = command(&workspace, &source, &mut gate).await;
        assert!(
            output.contains("NON_GIT_TEMP_FIXTURES_DISTINCT"),
            "{output}"
        );
        assert_eq!(
            key_before,
            newt_core::workspace_key::workspace_key_v2(&workspace).unwrap()
        );
        let scratch =
            PathBuf::from(std::fs::read_to_string(workspace.join("fixture-scratch-path")).unwrap());
        assert!(!scratch.starts_with(&workspace));
        assert!(!scratch.exists(), "normal completion must remove scratch");
        assert!(!outside.join("write").exists());
        assert_eq!(gate.queries, 1);
        eprintln!("test build_temp_fixtures_do_not_inherit_repository_identity ... ok");
    }

    async fn build_tests_can_bind_a_unix_socket_in_a_tempdir(root: &Path) {
        let (workspace, outside) = project(root, "socket-fixture");
        let executable = std::env::current_exe().unwrap();
        let short = tempfile::tempdir_in("/tmp").unwrap();
        let control = std::process::Command::new(&executable)
            .arg("--build-unix-socket-probe")
            .env("TMPDIR", short.path())
            .current_dir(&workspace)
            .output()
            .unwrap();
        assert!(
            control.status.success(),
            "short-path host control: {}",
            String::from_utf8_lossy(&control.stderr)
        );
        #[cfg(target_os = "linux")]
        {
            // Keep the unrestricted-network permission case below intact and
            // separately exercise private/fallback mode on both build routes.
            build_network_probe(
                root,
                "build_tests_can_bind_a_unix_socket_in_a_tempdir",
                "--build-unix-socket-probe",
                "BUILD_UNIX_SOCKET_PRIVATE_PAIR_CONFIRMED",
            )
            .await;
            if argv_probes_only() {
                return;
            }
        }
        let mut gate = CachedBuildGate {
            workspace: workspace.to_string_lossy().into_owned(),
            allow: true,
            queries: 0,
        };
        let source = cargo_probe(&workspace, "--build-unix-socket-probe");
        let output = command(&workspace, &source, &mut gate).await;
        assert!(
            output.contains("BUILD_UNIX_SOCKET_ROUNDTRIP_CONFIRMED"),
            "{output}"
        );
        eprintln!(
            "{}",
            output
                .lines()
                .find(|line| line.contains("BUILD_UNIX_SOCKET_ROUNDTRIP_CONFIRMED"))
                .unwrap()
        );
        let scratch =
            PathBuf::from(std::fs::read_to_string(workspace.join("socket-scratch-path")).unwrap());
        assert!(!scratch.starts_with(&workspace));
        assert!(!scratch.exists(), "normal completion must remove scratch");
        assert!(!outside.join("write").exists());
        assert_eq!(gate.queries, 1);
        eprintln!("test build_tests_can_bind_a_unix_socket_in_a_tempdir ... ok");
    }

    /// #3778. The macOS runtime read base must exclude other terminals.
    /// Linux exercises private allocation in its own devpts instance.
    #[cfg(target_os = "macos")]
    async fn build_tests_refuse_host_ptys(root: &Path) {
        let (workspace, outside) = project(root, "pty-fixture");
        // Keep an independently allocated fixture terminal alive throughout
        // the confined probe. Never open or modify the operator's terminal.
        let other = tests_pty::Pty::open();
        let named = std::process::Command::new("/usr/bin/tty")
            .stdin(other.slave_stdio())
            .output()
            .unwrap();
        assert!(named.status.success());
        let other_path = String::from_utf8(named.stdout).unwrap();
        let mut gate = CachedBuildGate {
            workspace: workspace.to_string_lossy().into_owned(),
            allow: true,
            queries: 0,
        };
        let source = cargo_probe(
            &workspace,
            &format!("--build-pty-probe '{}'", other_path.trim()),
        );
        // Also drive the shell route. It must use the same device list.
        let pipeline = format!("{source} && printf checked");
        let shell = command(&workspace, &pipeline, &mut gate).await;
        assert!(
            shell.contains("BUILD_HOST_PTY_DENIED") && shell.contains("checked"),
            "{shell}"
        );
        let output = command(&workspace, &source, &mut gate).await;
        assert!(output.contains("BUILD_HOST_PTY_DENIED"), "{output}");
        assert!(!outside.join("write").exists());
        assert_eq!(gate.queries, 2);
        eprintln!("test build_tests_refuse_host_ptys ... ok");
    }

    async fn denied_build_runs_no_pipeline_stage_or_redirection(root: &Path) {
        let (workspace, outside) = project(root, "denied");
        let scratch = newt_core::confined_exec::build_scratch_dir(&workspace);
        let mut gate = CachedBuildGate {
            workspace: workspace.to_string_lossy().into_owned(),
            allow: false,
            queries: 0,
        };
        let source = format!("cargo build --lib --offline 2>&1 | grep {MARKER} > denied-output; printf ran > denied-stage");
        let output = command(&workspace, &source, &mut gate).await;
        assert_eq!(
            gate.queries, 1,
            "denial must precede worker execution: {output}"
        );
        for name in [
            "build-count",
            "denied-output",
            "denied-stage",
            "target/debug/libbrush_build_fixture.rlib",
        ] {
            assert!(
                !workspace.join(name).exists(),
                "denied invocation created {name}: {output}"
            );
        }
        assert!(!outside.join("write").exists());
        assert!(!scratch.parent().unwrap().exists());
        eprintln!("test denied_build_runs_no_pipeline_stage_or_redirection ... ok");
    }

    async fn cached_build_formats_with_native_cargo_subcommand(root: &Path) {
        let (workspace, outside) = project(root, "format");
        let original = std::fs::read_to_string(workspace.join("src/lib.rs")).unwrap();
        let mut gate = CachedBuildGate {
            workspace: workspace.to_string_lossy().into_owned(),
            allow: true,
            queries: 0,
        };
        let output = command(
            &workspace,
            "cargo fmt --all && printf formatted > fmt-marker",
            &mut gate,
        )
        .await;
        assert!(
            workspace.join("fmt-marker").is_file(),
            "native cargo fmt did not reach its success marker: {output}"
        );
        assert_eq!(
            std::fs::read_to_string(workspace.join("fmt-marker")).unwrap(),
            "formatted",
            "native cargo fmt failed: {output}"
        );
        assert_ne!(
            std::fs::read_to_string(workspace.join("src/lib.rs")).unwrap(),
            original,
            "the native formatter must actually change the deliberately unformatted source"
        );
        assert!(
            !workspace.join("build-count").exists(),
            "fmt must not be rewritten into a build"
        );
        assert!(!outside.join("write").exists());
        assert_eq!(gate.queries, 1, "one prepared Build admission: {output}");
        eprintln!("test cached_build_formats_with_native_cargo_subcommand ... ok");
    }

    /// Real kernel grounding for the framing reader's one authoritative result:
    /// both output descriptors refuse pathname reopens, while the framed result
    /// and bounded diagnostic mode copy still arrive in private and fallback mode.
    #[cfg(target_os = "linux")]
    async fn worker_result_channel_is_not_reopenable(root: &Path) {
        use newt_core::confined_exec::build_tool_caveats;
        let (workspace, _) = project(root, "worker-result-channel");
        // Exercise the hardened result channel with default private scratch;
        // the host must consume socketpair output, never a private scratch file.
        let previous_scratch = std::env::var_os("NEWT_BUILD_SCRATCH_DIR");
        std::env::remove_var("NEWT_BUILD_SCRATCH_DIR");
        // This fixture measures its direct parent, so run it under Brush
        // itself. A Cargo test would measure Cargo's pipes instead. The
        // caller below already has exec authority in this workspace.
        let probe = workspace.join("target/worker-channel");
        std::fs::copy(std::env::current_exe().unwrap(), &probe).unwrap();
        let source =
            "cargo build --lib --offline && ./target/worker-channel --worker-result-channel-probe";
        let brush = execute_tool(
            "run_command",
            &serde_json::json!({"command": source}),
            workspace.to_str().unwrap(),
            false,
            100,
            &build_tool_caveats(&workspace),
            &mut NoMcp,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        )
        .await;
        match previous_scratch {
            Some(value) => std::env::set_var("NEWT_BUILD_SCRATCH_DIR", value),
            None => std::env::remove_var("NEWT_BUILD_SCRATCH_DIR"),
        }
        assert!(brush.contains("WORKER_RESULT_STDOUT_INTACT"), "{brush}");
        assert!(brush.contains("WORKER_RESULT_STDERR_INTACT"), "{brush}");
        let private = brush.contains("Build isolation: private loopback only");
        let fallback = brush.contains("Build isolation: deny-all fallback");
        assert!(private || fallback, "missing build mode: {brush}");
        assert_build_mode(&brush, "worker_result_channel_is_not_reopenable", "Brush");
        let mode = if private {
            "private loopback only"
        } else {
            "deny-all fallback"
        };
        eprintln!("worker result and mode intact: {mode}");
        for fd in [1, 2] {
            assert!(
                brush.contains(&format!("WORKER_RESULT_FD{fd}_REOPEN=denied")),
                "{brush}"
            );
        }
        eprintln!("test worker_result_channel_is_not_reopenable ... ok");
    }

    async fn cached_build_retains_output_beyond_64kib(root: &Path) {
        let (workspace, _) = project(root, "capture");
        // Well within Newt's finite 1 MiB capture policy, but beyond Brush's
        // former 64 KiB default. The body contains no credentials or secrets.
        let mut payload = String::from("CAPTURE_HEAD_SENTINEL\n");
        for index in 0..4096 {
            if index == 2048 {
                payload.push_str("CAPTURE_MIDDLE_SENTINEL\n");
            }
            payload.push_str(&format!(
                "capture-line-{index:04}: deterministic retained output\n"
            ));
        }
        payload.push_str("CAPTURE_TAIL_SENTINEL\n");
        assert!(payload.len() > 64 * 1024 && payload.len() < 1024 * 1024);
        std::fs::write(workspace.join("capture.txt"), &payload).unwrap();
        let (_, retained) = captured_command(&workspace, false).await;
        for marker in [
            "CAPTURE_HEAD_SENTINEL",
            "CAPTURE_MIDDLE_SENTINEL",
            "CAPTURE_TAIL_SENTINEL",
        ] {
            assert!(
                retained.contains(marker),
                "retained source lost {marker}: captured {} of {} payload bytes",
                retained.len(),
                payload.len()
            );
        }
        assert!(
            retained.contains(&payload),
            "the entire approved capture must remain retrievable"
        );
        eprintln!("test cached_build_retains_output_beyond_64kib ... ok");
    }

    async fn cached_build_reports_bounded_capture_loss(root: &Path) {
        let (workspace, _) = project(root, "capture-limit");
        let payload = format!(
            "OVER_LIMIT_HEAD\n{}\nOVER_LIMIT_UNAVAILABLE_TAIL\n",
            "bounded capture payload\n".repeat(50_000)
        );
        assert!(payload.len() > 1024 * 1024);
        std::fs::write(workspace.join("capture.txt"), &payload).unwrap();
        let (output, retained) = captured_command(&workspace, true).await;
        let notice = "stdout and stderr capture truncated; omitted bytes are unavailable";
        assert!(
            output.contains(notice),
            "presentation must disclose capture loss (retained notice={}, retained bytes={})",
            retained.contains(notice),
            retained.len()
        );
        assert!(
            retained.contains(notice),
            "retained source must disclose capture loss"
        );
        assert!(!retained.contains("OVER_LIMIT_UNAVAILABLE_TAIL"));
        assert_eq!(retained.matches("OVER_LIMIT_HEAD").count(), 2);
        assert!(
            retained.len() <= 2 * 1024 * 1024 + 1024,
            "capture must stay within the finite per-stream policy"
        );
        eprintln!("test cached_build_reports_bounded_capture_loss ... ok");
    }

    async fn captured_command(workspace: &Path, both: bool) -> (String, String) {
        // Exercise the real capture limits without requiring a second Seatbelt
        // profile. On macOS the output comes from the Cargo test itself.
        #[cfg(target_os = "macos")]
        let source = {
            let args = if both {
                "--build-capture both"
            } else {
                "--build-capture"
            };
            // The builtin keeps the output on the Brush path under test.
            format!("{} && printf ''", cargo_probe(workspace, args))
        };
        #[cfg(target_os = "linux")]
        let source = if both {
            "cargo --version >/dev/null && cat capture.txt && cat capture.txt >&2"
        } else {
            "cargo --version >/dev/null && cat capture.txt"
        };
        let mut gate = CachedBuildGate {
            workspace: workspace.to_string_lossy().into_owned(),
            allow: true,
            queries: 0,
        };
        let store = SessionSpillStore::new([83; 16]);
        let mut caveats = newt_core::confined_exec::workspace_confined_caveats(workspace);
        // The Linux producer needs only cat. The macOS build uses no
        // ordinary external command.
        caveats.exec = if cfg!(target_os = "macos") {
            Scope::none()
        } else {
            Scope::only(["cat".to_owned()])
        };
        caveats.net = Scope::All;
        let output = execute_tool_with_offload(
            "run_command",
            &serde_json::json!({"command": source}),
            &workspace.to_string_lossy(),
            false,
            8,
            &caveats,
            &mut NoMcp,
            None,
            None,
            None,
            None,
            Some(&mut gate),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            true,
            Some(&store),
            None,
        )
        .await;
        assert_eq!(gate.queries, 1, "one prepared Build admission");
        let handle = output
            .split("spill:")
            .nth(1)
            .and_then(|part| part.split('"').next())
            .expect("bounded presentation must expose a retained output handle");
        let cid = SpillCid::parse(handle).expect("canonical spill CID");
        let record = store.fetch(&cid).expect("retrievable retained source");
        (output, record.redacted_text)
    }

    /// Whether `pid` can still act. An exited process that its parent has not
    /// reaped yet still answers signal zero, so on Linux it is ruled out first
    /// (#3638). A cancelled build leaves such a child to whatever adopts it.
    fn process_running(pid: u32) -> bool {
        #[cfg(target_os = "linux")]
        if !std::fs::read_to_string(format!("/proc/{pid}/status"))
            .is_ok_and(|status| !status.contains("State:\tZ"))
        {
            return false;
        }
        // SAFETY: signal zero probes only the fixture-owned PID and has no
        // memory effects. EPERM would still mean the process exists.
        let exists = unsafe { libc::kill(pid as libc::pid_t, 0) == 0 };
        exists || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }

    /// #3638: an exited child whose parent is slow to reap it is not running.
    #[cfg(target_os = "linux")]
    fn assert_unreaped_child_is_not_running() {
        let mut child = std::process::Command::new("true").spawn().unwrap();
        // SAFETY: waits for this fixture's own child and leaves it unreaped.
        // An all-zero `siginfo_t` is a valid output buffer.
        let waited = unsafe {
            let mut info: libc::siginfo_t = std::mem::zeroed();
            libc::waitid(
                libc::P_PID,
                child.id(),
                &mut info,
                libc::WEXITED | libc::WNOWAIT,
            )
        };
        assert_eq!(waited, 0);
        assert!(!process_running(child.id()), "a zombie counted as running");
        child.wait().unwrap();
    }

    async fn cancelled_build_stops_descendants_before_scratch_cleanup(root: &Path) {
        #[cfg(target_os = "linux")]
        assert_unreaped_child_is_not_running();
        let (workspace, _) = project(root, "cancel");
        let mut gate = CachedBuildGate {
            workspace: workspace.to_string_lossy().into_owned(),
            allow: true,
            queries: 0,
        };
        // The actual Cargo build-script descendant is bounded so a red run
        // cleans up naturally even when future-drop cancellation is broken.
        // Publishing its own PID avoids depending on shell job-control support.
        std::fs::write(
            workspace.join("build.rs"),
            r#"
            fn main() {
                std::fs::write("scratch-path", std::env::var("TMPDIR").unwrap()).unwrap();
                std::fs::write("child-pid", std::process::id().to_string()).unwrap();
                std::thread::sleep(std::time::Duration::from_secs(5));
                std::fs::write("post-cancel-effect", "finished").unwrap();
            }
        "#,
        )
        .unwrap();
        let source = "printf '%s' \"$$\" > worker-pid; cargo build --lib --offline; printf finished > post-worker-cancel-effect";
        let mut action = Box::pin(command(&workspace, source, &mut gate));
        let ready = async {
            loop {
                if let Ok(pid) = std::fs::read_to_string(workspace.join("child-pid")) {
                    if let Ok(pid) = pid.parse::<u32>() {
                        break pid;
                    }
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        let child = tokio::select! {
            result = &mut action => panic!("worker finished before cancellation marker: {result}"),
            ready = tokio::time::timeout(Duration::from_secs(10), ready) => {
                ready.expect("real worker must publish its descendant PID")
            }
        };
        let worker: u32 = std::fs::read_to_string(workspace.join("worker-pid"))
            .unwrap()
            .parse()
            .unwrap();
        let scratch =
            PathBuf::from(std::fs::read_to_string(workspace.join("scratch-path")).unwrap());
        assert_ne!(worker, std::process::id(), "worker PID must be isolated");
        assert!(worker > 1 && child > 1);
        assert!(
            scratch.is_dir(),
            "worker must own live scratch before cancel"
        );
        assert!(process_running(worker) && process_running(child));
        drop(action);

        let started = Instant::now();
        let mut cleanup_before_stop = false;
        let mut stopped_within_deadline = false;
        loop {
            let running = process_running(worker) || process_running(child);
            // Recheck after observing cleanup so orderly shutdown between the
            // first PID probe and the filesystem probe is not a false failure.
            cleanup_before_stop |=
                running && !scratch.exists() && (process_running(worker) || process_running(child));
            if !running {
                stopped_within_deadline = started.elapsed() < Duration::from_secs(2);
                break;
            }
            if started.elapsed() >= Duration::from_secs(7) {
                // Restrict cleanup to this authenticated fixture worker's own
                // process group; never leave test work behind after a failure.
                newt_core::confined_exec::kill_process_group(worker);
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let cleanup_deadline = Instant::now() + Duration::from_secs(2);
        while scratch.exists() && Instant::now() < cleanup_deadline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            stopped_within_deadline && !cleanup_before_stop,
            "cancel must stop worker and child before cleanup: stopped promptly={stopped_within_deadline}, premature cleanup={cleanup_before_stop}"
        );
        assert!(!scratch.exists(), "scratch must be cleaned after shutdown");
        assert!(
            !workspace.join("post-cancel-effect").exists(),
            "canceled source must not reach its remaining stage"
        );
        assert!(!workspace.join("post-worker-cancel-effect").exists());
        assert_eq!(gate.queries, 1, "one prepared Build admission");
        eprintln!("test cancelled_build_stops_descendants_before_scratch_cleanup ... ok");
    }

    async fn alternate_engine_retains_scratch_until_execution_finishes(root: &Path) {
        // #3778. A compound build still needs Brush's per-stage checks
        // when the preferred shell is different. Keep the scratch lease
        // until the child finishes or is cancelled, whichever comes first.
        for engine in ["safe-subset", "host"] {
            std::env::set_var("NEWT_SHELL_ENGINE", engine);
            let (workspace, _) = project(root, &format!("lease-{engine}"));
            let mut gate = CachedBuildGate {
                workspace: workspace.to_string_lossy().into_owned(),
                allow: true,
                queries: 0,
            };
            std::fs::write(
                workspace.join("build.rs"),
                r#"
                fn main() {
                    std::fs::write("scratch-path", std::env::var("TMPDIR").unwrap()).unwrap();
                    std::fs::write("child-pid", std::process::id().to_string()).unwrap();
                    std::thread::sleep(std::time::Duration::from_secs(2));
                }
            "#,
            )
            .unwrap();
            let mut action = Box::pin(command_with_exec(
                &workspace,
                "cargo build --lib --offline | cat",
                &mut gate,
                Scope::only(["cat".to_owned()]),
            ));
            let ready = async {
                loop {
                    if let Ok(pid) = std::fs::read_to_string(workspace.join("child-pid")) {
                        if let Ok(pid) = pid.parse::<u32>() {
                            break pid;
                        }
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            };
            let child = tokio::select! {
                result = &mut action => panic!("{engine} finished before descendant marker: {result}"),
                ready = tokio::time::timeout(Duration::from_secs(10), ready) => {
                    ready.expect("real build must publish its descendant PID")
                }
            };
            let scratch =
                PathBuf::from(std::fs::read_to_string(workspace.join("scratch-path")).unwrap());
            assert!(scratch.is_dir() && process_running(child));
            drop(action);
            let mut premature_cleanup = false;
            let deadline = Instant::now() + Duration::from_secs(8);
            while Instant::now() < deadline {
                let running = process_running(child);
                premature_cleanup |= running && !scratch.exists() && process_running(child);
                if !running && !scratch.exists() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert!(
                !premature_cleanup,
                "{engine} removed scratch while its build descendant still ran"
            );
            assert!(
                !process_running(child),
                "bounded {engine} child must finish"
            );
            assert!(!scratch.exists(), "{engine} owner must release scratch");
            assert_eq!(gate.queries, 1);
            std::env::set_var("NEWT_SHELL_ENGINE", "brush");
            eprintln!(
                "test alternate_engine_retains_scratch_until_execution_finishes ({engine}) ... ok"
            );
        }
    }
}

#[cfg(target_os = "linux")]
#[path = "common/toolchains.rs"]
mod toolchains;

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 11:02 EST | Date: 2026-12-27
