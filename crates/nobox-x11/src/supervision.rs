//! Display-manager session lifetime and X11 event-loop supervision.

use std::{
    env,
    fs::File,
    io,
    os::{
        fd::OwnedFd,
        unix::{net::UnixDatagram, process::ExitStatusExt},
    },
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use rustix::process::{Pid, Signal, kill_process};
use signal_hook::{
    consts::{SIGHUP, SIGINT, SIGTERM},
    iterator::Signals,
};
use x11rb::{
    CURRENT_TIME,
    connection::Connection,
    protocol::{
        Event,
        xproto::{ConnectionExt, CreateWindowAux, WindowClass},
    },
};

const SUPERVISOR_PID: &str = "NOBOX_X11_SUPERVISOR_PID";
const DISARM: u32 = 0;
const HANDOFF: u32 = u32::MAX;
const INTERVAL: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(250);
const MISSES: u8 = 4;

// Only a direct child of the login supervisor receives a private socket as
// stdin. Duplicate it close-on-exec and restore ordinary login stdin before
// spawning any application, panel, or session helper.
pub(crate) fn child_socket() -> Result<Option<UnixDatagram>> {
    let parent = rustix::process::getppid().map(|pid| pid.as_raw_pid());
    let supervisor = env::var(SUPERVISOR_PID)
        .ok()
        .and_then(|pid| pid.parse().ok());
    if supervisor.is_none() || supervisor != parent {
        return Ok(None);
    }
    let socket = UnixDatagram::from(rustix::io::fcntl_dupfd_cloexec(io::stdin(), 3)?);
    rustix::stdio::dup2_stdin(File::open("/dev/null")?)?;
    Ok(Some(socket))
}

pub(crate) fn announce(socket: &Option<UnixDatagram>, window: u32) -> Result<()> {
    if let Some(socket) = socket {
        socket.send(&window.to_ne_bytes())?;
    }
    Ok(())
}

pub(crate) fn disarm(socket: &Option<UnixDatagram>, handoff: bool) -> Result<()> {
    announce(socket, if handoff { HANDOFF } else { DISARM })
}

pub(crate) fn run() -> Result<()> {
    let mut signals = Signals::new([SIGHUP, SIGINT, SIGTERM])?;
    let target = Arc::new(AtomicU64::new(0));
    let (reports, stalls) = mpsc::sync_channel(1);
    let watched = Arc::clone(&target);
    if let Err(error) = thread::Builder::new()
        .name("nobox-wm-probe".into())
        .spawn(move || {
            loop {
                if let Err(error) = probe_display(&watched, &reports) {
                    eprintln!("nobox session: X11 health probe unavailable: {error}");
                    thread::sleep(INTERVAL);
                }
            }
        })
    {
        eprintln!("nobox session: could not start X11 health probe: {error}");
    }

    let mut attempts = 0;
    let mut generation = 0_u32;
    loop {
        let started = Instant::now();
        let (socket, mut child) = match launch_manager(generation != 0) {
            Ok(child) => child,
            Err(error) if attempts != 0 => {
                eprintln!("nobox session: could not start replacement: {error:#}");
                if wait_to_retry(&mut attempts, Duration::ZERO, &mut signals)? {
                    continue;
                }
                return Ok(());
            }
            Err(error) => return Err(error),
        };
        let mut ending = None;
        let mut handoff = false;
        let status = loop {
            // Reap first, then drain announcements so a final handoff or ready
            // message is observed even when the child exits immediately.
            let status = child.try_wait()?;
            let mut bytes = [0; 4];
            while let Ok(4) = socket.recv(&mut bytes) {
                match u32::from_ne_bytes(bytes) {
                    DISARM => target.store(0, Ordering::Release),
                    HANDOFF => {
                        target.store(0, Ordering::Release);
                        handoff = true;
                    }
                    window => {
                        generation += 1;
                        // XIDs can be reused after a connection closes.
                        let identity = u64::from(generation) << 32 | u64::from(window);
                        target.store(identity, Ordering::Release);
                    }
                }
            }
            if let Some(status) = status {
                break status;
            }
            for signal in signals.pending() {
                let signal = Signal::from_named_raw(signal).expect("registered POSIX signal");
                if signal != Signal::HUP {
                    ending.get_or_insert_with(Instant::now);
                }
                forward(&child, signal);
            }
            if ending.is_some_and(|time| time.elapsed() >= INTERVAL) {
                child.kill()?;
            } else if let Ok((identity, observed)) = stalls.try_recv()
                && identity == target.load(Ordering::Acquire)
                && observed.elapsed() < POLL * 2
                && ending.is_none()
            {
                eprintln!(
                    "nobox session: X11 responds but the manager missed {MISSES} selection probes; recovering"
                );
                child.kill()?;
            }
            thread::sleep(POLL);
        };
        target.store(0, Ordering::Release);
        if ending.is_some() || status.success() {
            return Ok(());
        }
        // Even the first manager can be OOM-killed before taking ownership.
        // Configuration and display-ownership errors on login surface immediately.
        if handoff || (generation == 0 && status.signal().is_none()) {
            bail!("X11 session process exited with {status}");
        }
        eprintln!("nobox session: manager exited ({status})");
        if !wait_to_retry(&mut attempts, started.elapsed(), &mut signals)? {
            return Ok(());
        }
    }
}

fn launch_manager(recovering: bool) -> Result<(UnixDatagram, Child)> {
    let (socket, child_socket) = UnixDatagram::pair()?;
    socket.set_nonblocking(true)?;
    let mut command = Command::new(env::current_exe()?);
    command
        .env(SUPERVISOR_PID, std::process::id().to_string())
        .arg("run")
        .stdin(Stdio::from(OwnedFd::from(child_socket)));
    if recovering {
        command.arg("--no-autostart");
    }
    let child = command.spawn().context("launch X11 manager")?;
    Ok((socket, child))
}

fn retry_delay(attempts: &mut usize, uptime: Duration) -> Option<Duration> {
    if uptime >= Duration::from_secs(120) {
        *attempts = 0;
    }
    let seconds = *[1, 2, 4].get(*attempts)?;
    *attempts += 1;
    Some(Duration::from_secs(seconds))
}

fn wait_to_retry(attempts: &mut usize, uptime: Duration, signals: &mut Signals) -> Result<bool> {
    let delay = retry_delay(attempts, uptime).context("repeated X11 recovery failures")?;
    eprintln!("nobox session: recovering in {}s", delay.as_secs());
    let started = Instant::now();
    while started.elapsed() < delay {
        if signals
            .pending()
            .any(|signal| signal == SIGTERM || signal == SIGINT)
        {
            return Ok(false);
        }
        thread::sleep(POLL);
    }
    Ok(true)
}

fn forward(child: &Child, signal: Signal) {
    if let Some(pid) = Pid::from_raw(child.id() as i32) {
        let _ = kill_process(pid, signal);
    }
}

fn probe_display(target: &AtomicU64, reports: &mpsc::SyncSender<(u64, Instant)>) -> Result<()> {
    let (connection, screen) = x11rb::connect(None)?;
    let root = connection.setup().roots[screen].root;
    let window = connection.generate_id()?;
    connection
        .create_window(
            0,
            window,
            root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_ONLY,
            0,
            &CreateWindowAux::new(),
        )?
        .check()?;
    let selection = connection
        .intern_atom(false, format!("WM_S{screen}").as_bytes())?
        .reply()?
        .atom;
    let timestamp = connection.intern_atom(false, b"TIMESTAMP")?.reply()?.atom;
    let mut misses = 0;
    let mut previous = 0;
    loop {
        let identity = target.load(Ordering::Acquire);
        if identity == 0 {
            misses = 0;
            thread::sleep(INTERVAL);
            continue;
        }
        if identity != previous {
            misses = 0;
            previous = identity;
        }
        // Both round trips use this independent connection. A server-wide
        // grab, suspend, or long scheduling gap invalidates the whole sample.
        let start = Instant::now();
        let owner = connection.get_selection_owner(selection)?.reply()?.owner;
        if owner != identity as u32 {
            misses = 0;
            thread::sleep(INTERVAL);
            continue;
        }
        connection.convert_selection(window, selection, timestamp, timestamp, CURRENT_TIME)?;
        connection.flush()?;
        thread::sleep(INTERVAL);
        let owner = connection.get_selection_owner(selection)?.reply()?.owner;
        let mut answered = false;
        while let Some(event) = connection.poll_for_event()? {
            if let Event::SelectionNotify(reply) = event {
                answered |= reply.requestor == window
                    && reply.selection == selection
                    && reply.target == timestamp
                    && reply.property == timestamp;
            }
        }
        if answered
            || owner != identity as u32
            || target.load(Ordering::Acquire) != identity
            || start.elapsed() > INTERVAL + Duration::from_secs(1)
        {
            misses = 0;
        } else {
            misses += 1;
            if misses == MISSES {
                let _ = reports.try_send((identity, Instant::now()));
                misses = 0;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_lived_managers_and_failed_spawns_share_one_retry_budget() {
        let mut attempts = 0;
        for (seconds, expected) in [
            (10, Some(1)),
            (0, Some(2)),
            (5, Some(4)),
            (0, None),
            (120, Some(1)),
        ] {
            assert_eq!(
                retry_delay(&mut attempts, Duration::from_secs(seconds)),
                expected.map(Duration::from_secs)
            );
        }
    }
}
