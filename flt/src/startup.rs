//! Taking over the terminal at start: raw mode, the capability probe, the
//! decision, the setup sequence, and arming the restore.

use std::io;
use std::process::Command;
use std::time::{Duration, Instant};

use flt_term::config::Config;
use flt_term::detect::{decide, probe_query, Decision, Environment, Output, Replies};
use flt_term::session::tty::{arm_restore, install_crash_handlers, Tty};
use flt_term::session::{restore_sequence, setup_sequence};

/// How long to wait for the terminal to answer the probe. The device
/// attributes reply ends the wait as soon as it arrives; this only bounds a
/// terminal (or ssh hop) that swallows everything.
const PROBE_TIMEOUT: Duration = Duration::from_millis(600);

pub struct Started {
    pub tty: Tty,
    pub decision: Decision,
    pub environment: Environment,
}

fn variable(name: &str) -> String {
    std::env::var(name).unwrap_or_default()
}

/// Everything known about the terminal before asking it.
pub fn environment(tty: &Tty, config: &Config) -> Environment {
    let tmux = !variable("TMUX").is_empty();
    let term = variable("TERM");
    let tmux_client_terminal = if tmux {
        Command::new("tmux")
            .args(["display-message", "-p", "#{client_termname} #{client_termtype}"])
            .output()
            .ok()
            .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
            .unwrap_or_default()
    } else {
        String::new()
    };
    Environment {
        term: term.clone(),
        term_program: variable("TERM_PROGRAM"),
        colorterm: variable("COLORTERM"),
        vte_version: variable("VTE_VERSION").parse().ok(),
        tmux,
        tmux_client_terminal,
        screen: !tmux && (!variable("STY").is_empty() || term.starts_with("screen")),
        windows_terminal: !variable("WT_SESSION").is_empty(),
        legacy_windows_console: false,
        ssh: !variable("SSH_CONNECTION").is_empty() || !variable("SSH_TTY").is_empty(),
        linux_console: is_linux_console(tty),
        framebuffer_writable: framebuffer_writable(),
        overrides: config.overrides.clone(),
    }
}

#[cfg(target_os = "linux")]
fn framebuffer_writable() -> bool {
    flt_term::framebuffer::device::writable()
}

#[cfg(not(target_os = "linux"))]
fn framebuffer_writable() -> bool {
    false
}

/// `/dev/tty1`..`/dev/tty63`: a Linux virtual console, not a pty.
fn is_linux_console(tty: &Tty) -> bool {
    // SAFETY: ttyname returns a pointer to a static buffer or null.
    let name = unsafe { libc::ttyname(tty.fd) };
    if name.is_null() {
        return false;
    }
    let name = unsafe { std::ffi::CStr::from_ptr(name) }.to_string_lossy().into_owned();
    is_console_name(&name)
}

fn is_console_name(name: &str) -> bool {
    name.strip_prefix("/dev/tty")
        .map_or(false, |number| !number.is_empty() && number.chars().all(|c| c.is_ascii_digit()))
}

pub fn start(config: &Config) -> io::Result<Started> {
    let mut tty = Tty::open()?;
    tty.enter_raw()?;
    install_crash_handlers();
    // Arm a minimal restore at once, so a failure during the probe still
    // gives the terminal back in cooked mode.
    arm_restore(tty.fd, tty.original(), Vec::new(), None);

    let environment = environment(&tty, config);
    if environment.tmux {
        // Kitty images and Sixel reach the outer terminal only with
        // passthrough allowed; this pane only, nothing global.
        let _ = Command::new("tmux").args(["set-option", "-p", "allow-passthrough", "on"]).output();
    }

    let replies = probe(&tty, &environment)?;
    let decision = decide(&environment, &replies);

    let console_fd = (decision.output == Output::Framebuffer).then_some(tty.fd);
    tty.write_all(setup_sequence(&decision).as_bytes())?;
    // Re-arm with the full restore now that there is something to undo.
    flt_term::session::tty::rearm(restore_sequence(&decision).into_bytes(), console_fd);
    Ok(Started { tty, decision, environment })
}

fn probe(tty: &Tty, environment: &Environment) -> io::Result<Replies> {
    let mut replies = Replies::default();
    tty.write_all(probe_query(environment).as_bytes())?;
    let deadline = Instant::now() + PROBE_TIMEOUT;
    let mut buffer = [0u8; 4096];
    while !replies.complete() {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        let read = tty.read_timeout(&mut buffer, Some(deadline - now))?;
        if read > 0 {
            replies.feed(&buffer[..read]);
        }
    }
    Ok(replies)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_numbered_ttys_are_consoles() {
        assert!(is_console_name("/dev/tty1"));
        assert!(is_console_name("/dev/tty12"));
        assert!(!is_console_name("/dev/tty"));
        assert!(!is_console_name("/dev/pts/3"));
        assert!(!is_console_name("/dev/ttyS0"));
        assert!(!is_console_name("/dev/ttyUSB0"));
    }
}
