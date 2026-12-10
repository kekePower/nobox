//! Separate optional standards-based panel process for Nobox.

mod wayland;
mod x11;

use std::{
    env,
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::mpsc::{self, RecvTimeoutError, Sender},
    thread::{self, JoinHandle},
    time::Duration,
};

use anyhow::Result;
use clap::{Parser, ValueEnum};
use nobox_config::{Config, config_path};
use nobox_desktop::{ApplicationCatalog, DesktopApplication};

pub(crate) fn load_launchers(config: &Config) -> Vec<DesktopApplication> {
    if config.panel.launchers.is_empty() {
        return Vec::new();
    }
    let catalog = ApplicationCatalog::discover();
    config
        .panel
        .launchers
        .iter()
        .filter_map(|desktop_id| catalog.find(desktop_id).cloned())
        .collect()
}

pub(crate) struct ChildReaper {
    sender: Option<Sender<Child>>,
    thread: Option<JoinHandle<()>>,
}

impl Default for ChildReaper {
    fn default() -> Self {
        Self::new()
    }
}

impl ChildReaper {
    pub(crate) const fn new() -> Self {
        Self {
            sender: None,
            thread: None,
        }
    }

    pub(crate) fn launch(&mut self, application: &DesktopApplication) {
        let Some((program, arguments)) = application.command.argv().split_first() else {
            return;
        };
        let mut process = if application.command.requires_terminal() {
            let terminal = env::var_os("TERMINAL")
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| "xterm".into());
            let mut process = Command::new(terminal);
            process.arg("-e").arg(program).args(arguments);
            process
        } else {
            let mut process = Command::new(program);
            process.args(arguments);
            process
        };
        if let Some(directory) = application.command.working_directory() {
            process.current_dir(directory);
        }
        process
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        match process.spawn() {
            Ok(child) => self.track(child),
            Err(error) => eprintln!(
                "nobox-panel: could not launch {}: {error}",
                application.desktop_id
            ),
        }
    }

    fn track(&mut self, child: Child) {
        if self.sender.is_none() {
            let (sender, receiver) = mpsc::channel::<Child>();
            if let Ok(thread) = thread::Builder::new()
                .name("nobox-panel-reaper".to_owned())
                .spawn(move || {
                    let mut children = Vec::<Child>::new();
                    loop {
                        if children.is_empty() {
                            match receiver.recv() {
                                Ok(child) => children.push(child),
                                Err(_) => break,
                            }
                        } else {
                            match receiver.recv_timeout(Duration::from_millis(100)) {
                                Ok(child) => children.push(child),
                                Err(RecvTimeoutError::Timeout) => {}
                                Err(RecvTimeoutError::Disconnected) => break,
                            }
                        }
                        children.retain_mut(|child| !matches!(child.try_wait(), Ok(Some(_))));
                    }
                })
            {
                self.sender = Some(sender);
                self.thread = Some(thread);
            }
        }
        if let Some(sender) = &self.sender {
            let _ = sender.send(child);
        }
    }
}

impl Drop for ChildReaper {
    fn drop(&mut self) {
        self.sender.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[derive(Debug, Parser)]
#[command(version, about)]
struct Cli {
    /// Read a specific Nobox configuration file.
    #[arg(long, value_name = "PATH")]
    config: Option<PathBuf>,
    /// X11 display, such as :2. Defaults to DISPLAY.
    #[arg(long)]
    display: Option<String>,
    /// Display-server frontend. Auto prefers Wayland when WAYLAND_DISPLAY is set.
    #[arg(long, value_enum, default_value_t = PanelBackend::Auto)]
    backend: PanelBackend,
    /// Notify the session supervisor after the first drawable surface commit.
    #[arg(long, hide = true)]
    ready: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
enum PanelBackend {
    Auto,
    X11,
    Wayland,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    #[cfg(target_os = "linux")]
    if cli.ready
        && let Some(expected) = env::var_os("NOBOX_PANEL_PARENT_PID")
    {
        use rustix::process::{Signal, getppid, set_parent_process_death_signal};
        set_parent_process_death_signal(Some(Signal::TERM))?;
        // The manager may have died between spawn and installing the signal.
        if getppid().map(|pid| pid.as_raw_pid().to_string().into()) != Some(expected) {
            return Ok(());
        }
    }
    let path = cli.config.map_or_else(config_path, Ok)?;
    let config = if path.exists() {
        Config::load(&path)?
    } else {
        Config::default()
    };
    if !config.panel.enabled {
        return Ok(());
    }
    match cli.backend {
        PanelBackend::Wayland => wayland::run(config, cli.ready),
        PanelBackend::X11 => x11::run(cli.display.as_deref(), config, cli.ready),
        PanelBackend::Auto if env::var_os("WAYLAND_DISPLAY").is_some() => {
            wayland::run(config, cli.ready)
        }
        PanelBackend::Auto => x11::run(cli.display.as_deref(), config, cli.ready),
    }
}
