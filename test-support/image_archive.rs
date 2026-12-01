//! Images written by hand for the tests that upload one (ADR 0055, ADR 0059): a ustar archive,
//! gzip in stored deflate blocks, and a static program for an image's `/bin`.
//!
//! The clean room links no implementation, the unpacker's included, so the bytes are written here
//! field by field. This one file is included with `#[path]` by the daemon's runtime vectors and the
//! SDK's managed tests; it is test support, never part of a production path.
#![allow(
    dead_code,
    reason = "each including test binary uses the part it needs and nothing else"
)]

use std::path::Path;

/// The program an image puts in its `/bin`: `cat <path>` and `sleep <seconds>`; `cat` of a path
/// it cannot open exits 3. For a workload (ADR 0056): `say <text>` writes `<text> out` to stdout
/// and `<text> err` to stderr, then waits for a signal, so a `SIGTERM` ends it; `connect <ip>
/// <port>` writes `rc=<rc> errno=<name>` of one TCP connect; `userns` writes `rc=<rc>` of an
/// `unshare(CLONE_NEWUSER)`; `env` writes its environment, one `NAME=value` a line. For the
/// user and the stop of a workload (bundle `0.35.0`): `ids` writes the `Uid:` and `Gid:` lines
/// of its `/proc/self/status` and its `/proc/self/uid_map`, then waits for a signal; `trap
/// <signal>` writes `trapping <signal>` once its handler is installed, and `got <signal>` and
/// exits 0 once that signal arrives; `ignore <signal>` writes `ignoring <signal>` once it
/// ignores that signal, then waits for another. The signals are the six a stop may name.
pub const IMAGE_PROGRAM: &str = r#"
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <netinet/in.h>
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>

extern char **environ;

static const char *errno_name(int number) {
    switch (number) {
    case 0: return "0";
    case ENETUNREACH: return "ENETUNREACH";
    case ECONNREFUSED: return "ECONNREFUSED";
    case EHOSTUNREACH: return "EHOSTUNREACH";
    case EPERM: return "EPERM";
    case EACCES: return "EACCES";
    case EINVAL: return "EINVAL";
    case ENOSPC: return "ENOSPC";
    case ENOSYS: return "ENOSYS";
    case ETIMEDOUT: return "ETIMEDOUT";
    default: return "other";
    }
}

/* The six signals a workload's stop may name. */
static int signal_number(const char *name) {
    if (!strcmp(name, "SIGTERM")) return SIGTERM;
    if (!strcmp(name, "SIGINT")) return SIGINT;
    if (!strcmp(name, "SIGQUIT")) return SIGQUIT;
    if (!strcmp(name, "SIGHUP")) return SIGHUP;
    if (!strcmp(name, "SIGUSR1")) return SIGUSR1;
    if (!strcmp(name, "SIGUSR2")) return SIGUSR2;
    return 0;
}

static volatile sig_atomic_t caught;

static void on_signal(int number) {
    (void)number;
    caught = 1;
}

int main(int argc, char **argv) {
    setvbuf(stdout, NULL, _IOLBF, 0);
    if (argc == 3 && !strcmp(argv[1], "say")) {
        printf("%s out\n", argv[2]);
        fprintf(stderr, "%s err\n", argv[2]);
        for (;;) pause();
    }
    if (argc == 4 && !strcmp(argv[1], "connect")) {
        struct sockaddr_in address;
        memset(&address, 0, sizeof address);
        address.sin_family = AF_INET;
        address.sin_port = htons((unsigned short)atoi(argv[3]));
        inet_pton(AF_INET, argv[2], &address.sin_addr);
        int fd = socket(AF_INET, SOCK_STREAM, 0);
        int rc = fd < 0 ? -1 : connect(fd, (struct sockaddr *)&address, sizeof address);
        int number = rc == 0 ? 0 : errno;
        printf("rc=%d errno=%s\n", rc, errno_name(number));
        return 0;
    }
    if (argc == 2 && !strcmp(argv[1], "userns")) {
        int rc = unshare(CLONE_NEWUSER);
        printf("rc=%d\n", rc);
        return 0;
    }
    if (argc == 2 && !strcmp(argv[1], "env")) {
        for (char **entry = environ; *entry; entry++) printf("%s\n", *entry);
        return 0;
    }
    if (argc == 3 && !strcmp(argv[1], "cat")) {
        int fd = open(argv[2], O_RDONLY);
        if (fd < 0) return 3;
        char buffer[4096];
        ssize_t n;
        while ((n = read(fd, buffer, sizeof buffer)) > 0) fwrite(buffer, 1, (size_t)n, stdout);
        return 0;
    }
    if (argc == 3 && !strcmp(argv[1], "sleep")) {
        sleep((unsigned)atoi(argv[2]));
        return 0;
    }
    if (argc == 2 && !strcmp(argv[1], "ids")) {
        char line[256];
        FILE *status = fopen("/proc/self/status", "r");
        if (!status) return 3;
        while (fgets(line, sizeof line, status))
            if (!strncmp(line, "Uid:", 4) || !strncmp(line, "Gid:", 4)) fputs(line, stdout);
        fclose(status);
        FILE *map = fopen("/proc/self/uid_map", "r");
        if (!map) return 3;
        while (fgets(line, sizeof line, map)) fputs(line, stdout);
        fclose(map);
        fflush(stdout);
        for (;;) pause();
    }
    if (argc == 3 && !strcmp(argv[1], "trap")) {
        int number = signal_number(argv[2]);
        if (number == 0) return 2;
        struct sigaction action;
        memset(&action, 0, sizeof action);
        action.sa_handler = on_signal;
        sigemptyset(&action.sa_mask);
        if (sigaction(number, &action, NULL) != 0) return 3;
        /* Blocked until sigsuspend, so a signal between the check and the wait is not lost. */
        sigset_t blocked, open;
        sigemptyset(&blocked);
        sigaddset(&blocked, number);
        if (sigprocmask(SIG_BLOCK, &blocked, &open) != 0) return 3;
        sigdelset(&open, number);
        printf("trapping %s\n", argv[2]);
        while (!caught) sigsuspend(&open);
        printf("got %s\n", argv[2]);
        fflush(stdout);
        return 0;
    }
    if (argc == 3 && !strcmp(argv[1], "ignore")) {
        int number = signal_number(argv[2]);
        if (number == 0) return 2;
        if (signal(number, SIG_IGN) == SIG_ERR) return 3;
        printf("ignoring %s\n", argv[2]);
        for (;;) pause();
    }
    return 2;
}
"#;

/// A ustar archive written by hand.
#[derive(Default)]
pub struct ImageTar(Vec<u8>);

impl ImageTar {
    pub fn entry(mut self, name: &str, flag: u8, mode: u32, data: &[u8]) -> Self {
        fn octal(field: &mut [u8], value: u64) {
            let width = field.len() - 1;
            field[..width].copy_from_slice(format!("{value:0width$o}").as_bytes());
            field[width] = 0;
        }
        let mut block = [0_u8; 512];
        block[..name.len()].copy_from_slice(name.as_bytes());
        octal(&mut block[100..108], u64::from(mode));
        octal(&mut block[108..116], 0);
        octal(&mut block[116..124], 0);
        octal(&mut block[124..136], data.len() as u64);
        octal(&mut block[136..148], 0);
        block[156] = flag;
        block[257..263].copy_from_slice(b"ustar\0");
        block[263..265].copy_from_slice(b"00");
        block[148..156].copy_from_slice(b"        ");
        let sum: u64 = block.iter().map(|&byte| u64::from(byte)).sum();
        octal(&mut block[148..155], sum);
        block[155] = b' ';
        self.0.extend_from_slice(&block);
        self.0.extend_from_slice(data);
        self.0
            .extend(std::iter::repeat_n(0, (512 - data.len() % 512) % 512));
        self
    }

    pub fn directory(self, name: &str) -> Self {
        self.entry(name, b'5', 0o755, b"")
    }

    pub fn file(self, name: &str, mode: u32, data: &[u8]) -> Self {
        self.entry(name, b'0', mode, data)
    }

    /// The archive with its two end blocks, gzip-compressed in stored deflate blocks.
    pub fn gzip(self) -> Vec<u8> {
        gzip_stored(&self.tar())
    }

    /// The archive with its two end blocks, uncompressed: an OCI `tar` layer.
    pub fn tar(mut self) -> Vec<u8> {
        self.0.extend(std::iter::repeat_n(0, 1024));
        self.0
    }
}

/// `bytes` as one gzip member whose deflate stream holds only stored blocks (RFC 1951 § 3.2.4).
pub fn gzip_stored(bytes: &[u8]) -> Vec<u8> {
    let mut crc = 0xffff_ffff_u32;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ 0xedb8_8320
            } else {
                crc >> 1
            };
        }
    }
    let mut out = vec![0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 0xff];
    let mut blocks = bytes.chunks(65_535).peekable();
    if blocks.peek().is_none() {
        out.extend_from_slice(&[1, 0, 0, 0xff, 0xff]);
    }
    while let Some(block) = blocks.next() {
        let length = u16::try_from(block.len()).expect("a stored block");
        out.push(u8::from(blocks.peek().is_none()));
        out.extend_from_slice(&length.to_le_bytes());
        out.extend_from_slice(&(!length).to_le_bytes());
        out.extend_from_slice(block);
    }
    out.extend_from_slice(&(!crc).to_le_bytes());
    out.extend_from_slice(
        &u32::try_from(bytes.len() % (1 << 32))
            .expect("ISIZE")
            .to_le_bytes(),
    );
    out
}

/// [`IMAGE_PROGRAM`] built with the host's `cc` as a static program, or the reason it is not.
pub fn image_program(directory: &Path) -> Result<Vec<u8>, String> {
    let source = directory.join("image-program.c");
    let built = directory.join("image-program");
    std::fs::write(&source, IMAGE_PROGRAM).expect("the program's source");
    let output = std::process::Command::new("cc")
        .args(["-static", "-O1", "-o"])
        .arg(&built)
        .arg(&source)
        .output()
        .map_err(|error| format!("no C compiler named cc: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "cc built no static program: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(std::fs::read(&built).expect("the built program"))
}
