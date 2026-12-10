//! Native GTK/libadwaita settings application for nobox.

mod panel_components;

use std::{
    cell::{Cell, RefCell},
    path::{Path, PathBuf},
    process::ExitCode,
    rc::Rc,
    time::Duration,
};

use adw::prelude::*;
use clap::Parser;
use gtk::{gdk, gio, glib};
use nobox_config::{
    AgentLaunchConfig, AgentPolicy, Config, LaunchPolicy, MAX_WORKSPACES, OutputConfig,
    OutputModeConfig, OutputPosition, OutputScale, OutputTransform, PanelPosition, PanelTaskScope,
    RgbColor, TitleAlignment, WorkspaceConfig, config_path,
};
use nobox_config::{ConfigDocument, SettingKey, SettingValue};
use nobox_desktop::{ApplicationCatalog, ApplicationCategory, DesktopApplication};
use nobox_runtime::{BackendKind, RunningInstance};
use nobox_x11::running_instance;

const APPLICATION_CATEGORIES: [ApplicationCategory; 11] = [
    ApplicationCategory::Accessories,
    ApplicationCategory::Development,
    ApplicationCategory::Education,
    ApplicationCategory::Games,
    ApplicationCategory::Graphics,
    ApplicationCategory::Internet,
    ApplicationCategory::Multimedia,
    ApplicationCategory::Office,
    ApplicationCategory::Science,
    ApplicationCategory::System,
    ApplicationCategory::Other,
];

#[derive(Debug, Parser)]
#[command(version, about = "Configure nobox through its validated TOML model")]
struct Cli {
    /// Edit a specific configuration file.
    #[arg(long, value_name = "PATH")]
    config: Option<PathBuf>,

    /// Exercise a mapped settings window and one save for the integration test.
    #[arg(long, hide = true)]
    test_save_follow_mouse: bool,
}

struct UiState {
    path: PathBuf,
    document: RefCell<ConfigDocument>,
    saved_source: RefCell<String>,
    source: gtk::TextBuffer,
    status: gtk::Label,
    preview: gtk::DrawingArea,
    synchronizing: Cell<bool>,
}

/// The fields one virtualized application row needs after discovery.
#[derive(Debug)]
struct ApplicationChoice {
    desktop_id: String,
    name: String,
    icon: Option<String>,
    category: ApplicationCategory,
    user_installed: bool,
    search_key: String,
}

impl From<DesktopApplication> for ApplicationChoice {
    fn from(application: DesktopApplication) -> Self {
        let DesktopApplication {
            desktop_id,
            name,
            icon,
            category,
            user_installed,
            ..
        } = application;
        let mut search_key = String::with_capacity(
            name.len()
                .saturating_add(desktop_id.len())
                .saturating_add(category.title().len())
                .saturating_add(2),
        );
        append_folded(&mut search_key, &name);
        append_folded(&mut search_key, &desktop_id);
        append_folded(&mut search_key, category.title());
        Self {
            desktop_id,
            name,
            icon,
            category,
            user_installed,
            search_key,
        }
    }
}

#[derive(Debug, Default)]
struct ApplicationFilter {
    query: String,
    category: Option<ApplicationCategory>,
}

impl ApplicationFilter {
    fn matches(&self, choice: &ApplicationChoice) -> bool {
        self.category
            .is_none_or(|category| category == choice.category)
            && (self.query.is_empty() || choice.search_key.contains(&self.query))
    }
}

struct ApplicationPicker {
    group: adw::PreferencesGroup,
    state: Rc<UiState>,
    launch: Rc<RefCell<AgentLaunchConfig>>,
    model: RefCell<Option<(gtk::ListView, gtk::NoSelection)>>,
}

impl ApplicationPicker {
    fn new(state: &Rc<UiState>, launch: Rc<RefCell<AgentLaunchConfig>>) -> Self {
        Self {
            group: adw::PreferencesGroup::new(),
            state: Rc::clone(state),
            launch,
            model: RefCell::new(None),
        }
    }

    fn load(&self) {
        if self.model.borrow().is_some() {
            return;
        }
        let model = populate_application_picker(&self.group, &self.state, Rc::clone(&self.launch));
        self.model.borrow_mut().replace(model);
    }

    fn refresh(&self) {
        if let Some((list, selection)) = self.model.borrow().as_ref() {
            list.set_model(Option::<&gtk::NoSelection>::None);
            list.set_model(Some(selection));
        }
    }

    fn set_policy(&self, policy: LaunchPolicy) {
        let enabled = policy != LaunchPolicy::Deny;
        self.group.set_visible(enabled);
        self.group.set_description(match policy {
            LaunchPolicy::AllowInstalled => {
                Some("Newly installed apps are allowed unless you select them here.")
            }
            _ => None,
        });
        self.group.set_title(match policy {
            LaunchPolicy::Deny => "",
            LaunchPolicy::AllowListed => "Allowed apps",
            LaunchPolicy::AllowInstalled => "Blocked apps",
        });
        if enabled {
            self.load();
        }
        self.refresh();
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let path = match cli.config.map_or_else(config_path, Ok) {
        Ok(path) => path,
        Err(error) => {
            eprintln!("nobox-settings: {error}");
            return ExitCode::FAILURE;
        }
    };
    let document = match ConfigDocument::load(&path) {
        Ok(document) => document,
        Err(error) => {
            eprintln!("nobox-settings: {error}");
            return ExitCode::FAILURE;
        }
    };
    let failed = Rc::new(Cell::new(false));
    let app = gtk::Application::builder()
        .application_id("com.kekepower.nobox.Settings")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.connect_startup(|_| {
        if let Err(error) = adw::init() {
            eprintln!("nobox-settings: could not initialize libadwaita: {error}");
        }
        if let Some(display) = gdk::Display::default() {
            let css = gtk::CssProvider::new();
            css.load_from_data(".settings-page row > box.header { min-height: 38px; }
                .settings-page row > box.header > box.title { margin-top: 4px; margin-bottom: 4px; }");
            gtk::style_context_add_provider_for_display(&display, &css, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
        }
    });
    let failed_activate = Rc::clone(&failed);
    app.connect_activate(move |app| {
        let state = match build_window(app, path.clone(), document.clone()) {
            Ok(state) => state,
            Err(error) => {
                eprintln!("nobox-settings: {error}");
                failed_activate.set(true);
                app.quit();
                return;
            }
        };
        if cli.test_save_follow_mouse {
            let app = app.clone();
            let failed = Rc::clone(&failed_activate);
            glib::timeout_add_local_once(Duration::from_millis(300), move || {
                apply_setting(&state, SettingKey::FollowMouse, SettingValue::Boolean(true));
                if apply_workspace_count(&state, 6).is_none() {
                    eprintln!("nobox-settings: integration desktop-count update failed");
                    failed.set(true);
                    app.quit();
                    return;
                }
                apply_setting(
                    &state,
                    SettingKey::WorkspaceNames,
                    SettingValue::TextList(
                        ["main", "web", "chat", "media", "five", "six"]
                            .map(str::to_owned)
                            .to_vec(),
                    ),
                );
                let source = buffer_text(&state.source);
                let launch_result = ConfigDocument::parse(&source).and_then(|mut document| {
                    document.set_agent_launch_policy(LaunchPolicy::AllowListed)?;
                    document.set_agent_launch_selection("nobox-settings-selected.desktop", true)?;
                    document.set_agent_launch_selection("nobox-settings-user.desktop", true)?;
                    document.set_agent_launch_user_entries(false)?;
                    panel_components::edit(
                        &mut document,
                        nobox_config::PanelItem::Clock,
                        panel_components::Change::Earlier,
                    )?;
                    Ok(document)
                });
                match launch_result {
                    Ok(document) => accept_document(&state, document),
                    Err(error) => {
                        eprintln!(
                            "nobox-settings: integration launch-policy update failed: {error}"
                        );
                        failed.set(true);
                        app.quit();
                        return;
                    }
                }
                if let Err(error) = save(&state) {
                    eprintln!("nobox-settings: integration save failed: {error}");
                    failed.set(true);
                    app.quit();
                } else {
                    println!("settings window mapped and saved {}", state.path.display());
                    glib::timeout_add_local_once(Duration::from_millis(500), move || app.quit());
                }
            });
        }
    });
    let arguments = ["nobox-settings"];
    let result = app.run_with_args(&arguments);
    if failed.get() || result != glib::ExitCode::SUCCESS {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

fn build_window(
    app: &gtk::Application,
    path: PathBuf,
    document: ConfigDocument,
) -> Result<Rc<UiState>, nobox_config::ConfigDocumentError> {
    let config = document.config()?;
    let original_source = document.source();
    let source = gtk::TextBuffer::new(None);
    source.set_text(&original_source);
    let status = gtk::Label::builder()
        .visible(false)
        .wrap(true)
        .selectable(true)
        .margin_start(16)
        .margin_end(16)
        .margin_top(5)
        .margin_bottom(5)
        .xalign(0.0)
        .hexpand(true)
        .css_classes(["dim-label"])
        .build();
    let preview = gtk::DrawingArea::builder()
        .height_request(98)
        .hexpand(true)
        .build();
    let state = Rc::new(UiState {
        path,
        document: RefCell::new(document),
        saved_source: RefCell::new(original_source),
        source,
        status,
        preview,
        synchronizing: Cell::new(false),
    });

    let stack = gtk::Stack::builder()
        .hexpand(true)
        .vexpand(true)
        .vhomogeneous(false)
        .build();
    stack.add_titled(
        &scroll_page(build_windows_page(&state, &config)),
        Some("windows"),
        "Windows",
    );
    stack.add_titled(
        &scroll_page(build_workspace_page(&state, &config)),
        Some("desktop"),
        "Desktop & displays",
    );
    stack.add_titled(
        &scroll_page(build_commands_page(&state, &config)),
        Some("commands"),
        "Keyboard & commands",
    );
    stack.add_titled(
        &scroll_page(build_appearance_page(&state, &config)),
        Some("appearance"),
        "Appearance",
    );
    stack.add_titled(
        &scroll_page(build_panel_page(&state, &config)),
        Some("panel"),
        "Panel",
    );
    stack.add_titled(
        &scroll_page(build_agent_page(&state, &config)),
        Some("agent"),
        "Agent access",
    );
    stack.add_titled(
        &build_advanced_page(&state),
        Some("advanced"),
        "Config file",
    );

    let sidebar = gtk::StackSidebar::builder()
        .stack(&stack)
        .width_request(158)
        .vexpand(true)
        .build();
    let content = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    content.append(&sidebar);
    content.append(&gtk::Separator::new(gtk::Orientation::Vertical));
    content.append(&stack);

    let save_button = gtk::Button::builder()
        .label("Save and apply")
        .css_classes(["suggested-action"])
        .build();
    let state_save = Rc::clone(&state);
    save_button.connect_clicked(move |_| {
        if let Err(error) = save(&state_save) {
            show_error(&state_save, &error.to_string());
        }
    });
    let title = adw::WindowTitle::new("Nobox Settings", "");
    let header = adw::HeaderBar::builder().title_widget(&title).build();
    header.pack_end(&save_button);

    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
    root.append(&header);
    root.append(&content);
    root.append(&state.status);

    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title("Nobox Settings")
        .default_width(860)
        .default_height(650)
        .content(&root)
        .build();
    let state_close = Rc::clone(&state);
    window.connect_close_request(move |window| {
        if buffer_text(&state_close.source) == *state_close.saved_source.borrow() {
            return glib::Propagation::Proceed;
        }
        let dialog = adw::MessageDialog::new(Some(window), Some("Discard unsaved changes?"), None);
        dialog.add_response("cancel", "Keep editing");
        dialog.add_response("discard", "Discard changes");
        dialog.set_close_response("cancel");
        dialog.set_default_response(Some("cancel"));
        dialog.set_response_appearance("discard", adw::ResponseAppearance::Destructive);
        let window = window.clone();
        dialog.connect_response(Some("discard"), move |_, _| {
            window.destroy();
        });
        dialog.present();
        glib::Propagation::Stop
    });
    install_preview(&state);
    let state_source = Rc::clone(&state);
    state.source.connect_changed(move |_| {
        if !state_source.synchronizing.get() {
            show_status(&state_source, "Unsaved changes", false);
        }
    });
    window.present();
    Ok(state)
}

fn page_box() -> gtk::Box {
    gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(12)
        .css_classes(["settings-page"])
        .margin_top(16)
        .margin_end(18)
        .margin_bottom(18)
        .margin_start(18)
        .build()
}

fn scroll_page(content: gtk::Box) -> gtk::ScrolledWindow {
    gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .child(&content)
        .build()
}

fn add_details(page: &gtk::Box, title: &str, content: &impl IsA<gtk::Widget>) {
    let label = gtk::Label::builder()
        .label(title)
        .height_request(30)
        .css_classes(["heading"])
        .build();
    let expander = gtk::Expander::builder()
        .label_widget(&label)
        .child(content)
        .build();
    expander.update_property(&[gtk::accessible::Property::Label(title)]);
    page.append(&expander);
}

fn build_windows_page(state: &Rc<UiState>, config: &Config) -> gtk::Box {
    let page = page_box();
    let focus = adw::PreferencesGroup::builder().title("Focus").build();
    add_switch(
        &focus,
        state,
        SettingKey::FocusNew,
        "Focus new windows",
        "",
        config.focus.focus_new,
    );
    add_switch(
        &focus,
        state,
        SettingKey::FollowMouse,
        "Focus windows under the pointer",
        "",
        config.focus.follow_mouse,
    );
    add_switch(
        &focus,
        state,
        SettingKey::PreventFocusStealing,
        "Prevent focus stealing",
        "Flag background windows that request focus.",
        config.focus.prevent_focus_stealing,
    );
    add_switch(
        &focus,
        state,
        SettingKey::RaiseOnFocus,
        "Raise focused windows",
        "",
        config.focus.raise_on_focus,
    );
    page.append(&focus);

    let interaction = adw::PreferencesGroup::builder().title("Movement").build();
    add_switch(
        &interaction,
        state,
        SettingKey::SnapToWindows,
        "Snap to nearby windows",
        "",
        config.mouse.snap_to_windows,
    );
    add_switch(
        &interaction,
        state,
        SettingKey::EdgeSnap,
        "Edge snap to halves, quarters, and maximize",
        "",
        config.mouse.edge_snap,
    );
    add_switch(
        &interaction,
        state,
        SettingKey::TearOffMaximize,
        "Drag maximized or snapped windows to restore",
        "",
        config.mouse.tear_off_maximize,
    );
    add_spin(
        &interaction,
        state,
        SettingKey::EdgeResistance,
        "Snap distance (px)",
        "",
        config.mouse.edge_resistance,
        0,
        256,
        1,
    );
    add_spin(
        &interaction,
        state,
        SettingKey::DragThreshold,
        "Drag threshold (px)",
        "",
        config.mouse.drag_threshold,
        0,
        256,
        1,
    );
    add_spin(
        &interaction,
        state,
        SettingKey::DoubleClickMs,
        "Titlebar double-click interval (ms)",
        "",
        config.mouse.double_click_ms,
        100,
        2_000,
        25,
    );
    add_switch(
        &interaction,
        state,
        SettingKey::CenterFreeSpace,
        "Center new windows in free space",
        "",
        config.placement.center_free_space,
    );
    page.append(&interaction);

    let overlays = adw::PreferencesGroup::new();
    add_switch(
        &overlays,
        state,
        SettingKey::SwitcherEnabled,
        "Show the window switcher",
        "",
        config.switcher.enabled,
    );
    add_spin(
        &overlays,
        state,
        SettingKey::SwitcherWidth,
        "Switcher width (px)",
        "",
        config.switcher.width,
        160,
        1_024,
        10,
    );
    add_spin(
        &overlays,
        state,
        SettingKey::SwitcherRowHeight,
        "Switcher row height (px)",
        "",
        config.switcher.row_height,
        16,
        64,
        1,
    );
    add_spin(
        &overlays,
        state,
        SettingKey::SwitcherMaxRows,
        "Visible switcher rows",
        "",
        config.switcher.max_rows,
        1,
        32,
        1,
    );
    add_switch(
        &overlays,
        state,
        SettingKey::OsdKeyChain,
        "Show key-chain HUD hints",
        "",
        config.osd.key_chain,
    );
    add_switch(
        &overlays,
        state,
        SettingKey::OsdWorkspace,
        "Show workspace switch OSD",
        "",
        config.osd.workspace,
    );
    add_switch(
        &overlays,
        state,
        SettingKey::OsdGeometry,
        "Show resize dimension OSD",
        "",
        config.osd.geometry,
    );
    add_spin(
        &overlays,
        state,
        SettingKey::OsdTimeoutMs,
        "OSD duration (ms)",
        "",
        config.osd.timeout_ms,
        150,
        5_000,
        50,
    );
    add_spin(
        &overlays,
        state,
        SettingKey::MenuWidth,
        "Menu width (px)",
        "",
        config.menu.width,
        120,
        1_024,
        10,
    );
    add_spin(
        &overlays,
        state,
        SettingKey::MenuRowHeight,
        "Menu row height (px)",
        "",
        config.menu.row_height,
        16,
        64,
        1,
    );
    add_spin(
        &overlays,
        state,
        SettingKey::MenuMaxRows,
        "Menu entries per page",
        "",
        config.menu.max_rows,
        2,
        32,
        1,
    );
    add_details(&page, "Window switcher and menus", &overlays);
    page
}

fn command_entry(state: &Rc<UiState>, key: SettingKey, text: &str, name: &str) -> gtk::Entry {
    let entry = gtk::Entry::builder()
        .text(text)
        .width_chars(8)
        .css_classes(["monospace"])
        .build();
    entry.update_property(&[gtk::accessible::Property::Label(name)]);
    let state = Rc::clone(state);
    entry.connect_changed(move |entry| {
        apply_setting(&state, key, SettingValue::Text(entry.text().to_string()));
    });
    entry
}

fn build_commands_page(state: &Rc<UiState>, config: &Config) -> gtk::Box {
    let page = page_box();
    let commands = adw::PreferencesGroup::builder()
        .title("Commands and shortcuts")
        .description("Shortcut modifiers: C = Ctrl, A = Alt, S = Shift, W = Super.")
        .build();
    let grid = gtk::Grid::builder()
        .column_spacing(10)
        .row_spacing(6)
        .build();
    for (column, title) in [(1, "Command"), (2, "Shortcut")] {
        grid.attach(
            &gtk::Label::builder()
                .label(title)
                .xalign(0.0)
                .css_classes(["heading"])
                .build(),
            column,
            0,
            1,
            1,
        );
    }
    for (index, (title, command, key, shortcut)) in [
        (
            "Terminal",
            &config.commands.terminal,
            SettingKey::TerminalCommand,
            Some((
                config.shortcuts.terminal.to_string(),
                SettingKey::TerminalShortcut,
            )),
        ),
        (
            "Full screenshot",
            &config.commands.screenshot,
            SettingKey::ScreenshotCommand,
            Some((
                config.shortcuts.screenshot.to_string(),
                SettingKey::ScreenshotShortcut,
            )),
        ),
        (
            "Window screenshot",
            &config.commands.window_screenshot,
            SettingKey::WindowScreenshotCommand,
            Some((
                config.shortcuts.window_screenshot.to_string(),
                SettingKey::WindowScreenshotShortcut,
            )),
        ),
        (
            "Log out",
            &config.commands.session,
            SettingKey::SessionCommand,
            None,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let row = index as i32 + 1;
        let label = gtk::Label::builder().label(title).xalign(0.0).build();
        grid.attach(&label, 0, row, 1, 1);
        let entry = command_entry(state, key, command, &format!("{title} command"));
        entry.set_hexpand(true);
        grid.attach(&entry, 1, row, 1, 1);
        if let Some((shortcut, key)) = shortcut {
            let entry = command_entry(state, key, &shortcut, &format!("{title} shortcut"));
            if key == SettingKey::TerminalShortcut {
                entry.set_tooltip_text(Some("Super+Enter also opens the terminal."));
            }
            grid.attach(&entry, 2, row, 1, 1);
        } else {
            entry.set_placeholder_text(Some("Built-in logout"));
        }
    }
    commands.add(&grid);
    page.append(&commands);
    let keyboard = adw::PreferencesGroup::builder()
        .description("Use XKB names. Leave fields blank for system defaults.")
        .build();
    add_text(
        &keyboard,
        state,
        "Layout",
        "Separate layouts with commas, e.g. us,no.",
        &config.keyboard.layout,
        |value| SettingValue::Text(value.to_owned()),
        SettingKey::KeyboardLayout,
    );
    add_text(
        &keyboard,
        state,
        "Model",
        "For example, pc105.",
        &config.keyboard.model,
        |value| SettingValue::Text(value.to_owned()),
        SettingKey::KeyboardModel,
    );
    add_text(
        &keyboard,
        state,
        "Variant",
        "Use one variant per layout, in the same order.",
        &config.keyboard.variant,
        |value| SettingValue::Text(value.to_owned()),
        SettingKey::KeyboardVariant,
    );
    add_text(
        &keyboard,
        state,
        "Options",
        "For example, compose:rwin.",
        &config.keyboard.options,
        |value| SettingValue::Text(value.to_owned()),
        SettingKey::KeyboardOptions,
    );
    add_details(&page, "Keyboard layout (Wayland)", &keyboard);
    page
}

fn build_workspace_page(state: &Rc<UiState>, config: &Config) -> gtk::Box {
    let page = page_box();
    let layout = adw::PreferencesGroup::builder()
        .title("Desktop layout")
        .build();
    let count_row = adw::SpinRow::with_range(
        1.0,
        f64::from(u32::try_from(MAX_WORKSPACES).unwrap_or(u32::MAX)),
        1.0,
    );
    count_row.set_title("Number of desktops");
    count_row.set_subtitle("Windows on removed desktops move to the last desktop.");
    count_row.set_value(config.workspaces.names.len() as f64);
    layout.add(&count_row);
    let columns_row = add_spin(
        &layout,
        state,
        SettingKey::WorkspaceColumns,
        "Grid columns",
        "Use 0 for a single row.",
        config.workspaces.columns,
        0,
        u32::try_from(config.workspaces.names.len()).unwrap_or(u32::MAX),
        1,
    );
    add_switch(
        &layout,
        state,
        SettingKey::WorkspaceWrap,
        "Wrap at the last desktop",
        "Applies to directional desktop shortcuts.",
        config.workspaces.wrap,
    );
    let initial_row = add_spin(
        &layout,
        state,
        SettingKey::InitialWorkspace,
        "Startup desktop",
        "",
        config.workspaces.initial,
        1,
        u32::try_from(config.workspaces.names.len()).unwrap_or(32),
        1,
    );
    page.append(&layout);

    let names = adw::PreferencesGroup::new();
    let controls = Rc::new(
        (0..MAX_WORKSPACES)
            .map(|index| {
                let row = adw::ActionRow::builder()
                    .title(format!("Desktop {}", index.saturating_add(1)))
                    .visible(index < config.workspaces.names.len())
                    .build();
                let entry = gtk::Entry::builder()
                    .text(
                        config
                            .workspaces
                            .names
                            .get(index)
                            .map_or_else(|| index.saturating_add(1).to_string(), Clone::clone),
                    )
                    .width_chars(16)
                    .valign(gtk::Align::Center)
                    .build();
                row.add_suffix(&entry);
                row.set_activatable_widget(Some(&entry));
                names.add(&row);
                (row, entry)
            })
            .collect::<Vec<_>>(),
    );
    let visible_count = Rc::new(Cell::new(config.workspaces.names.len()));
    for index in 0..controls.len() {
        let entry = controls[index].1.clone();
        let controls = Rc::clone(&controls);
        let visible_count = Rc::clone(&visible_count);
        let state = Rc::clone(state);
        entry.connect_changed(move |_| {
            if state.synchronizing.get() {
                return;
            }
            let names = controls
                .iter()
                .take(visible_count.get())
                .map(|(_, entry)| entry.text().trim().to_owned())
                .collect();
            apply_setting(
                &state,
                SettingKey::WorkspaceNames,
                SettingValue::TextList(names),
            );
        });
    }
    let controls_for_count = Rc::clone(&controls);
    let visible_count_for_count = Rc::clone(&visible_count);
    let state_for_count = Rc::clone(state);
    count_row.connect_value_notify(move |row| {
        if state_for_count.synchronizing.get() {
            return;
        }
        let rounded = row.value().round();
        if !(1.0..=MAX_WORKSPACES as f64).contains(&rounded) {
            return;
        }
        let count = rounded as u32;
        let Some(workspace) = apply_workspace_count(&state_for_count, count) else {
            state_for_count.synchronizing.set(true);
            row.set_value(visible_count_for_count.get() as f64);
            state_for_count.synchronizing.set(false);
            return;
        };
        let count = workspace.names.len();
        visible_count_for_count.set(count);
        state_for_count.synchronizing.set(true);
        for (index, (name_row, entry)) in controls_for_count.iter().enumerate() {
            name_row.set_visible(index < count);
            entry.set_text(
                workspace
                    .names
                    .get(index)
                    .map_or_else(|| index.saturating_add(1).to_string(), Clone::clone)
                    .as_str(),
            );
        }
        columns_row.adjustment().set_upper(count as f64);
        columns_row.set_value(f64::from(workspace.columns));
        initial_row.adjustment().set_upper(count as f64);
        initial_row.set_value(f64::from(workspace.initial));
        state_for_count.synchronizing.set(false);
    });
    add_details(&page, "Desktop names", &names);

    let margins = adw::PreferencesGroup::builder()
        .description("Space to reserve at each screen edge, in pixels.")
        .build();
    for (key, title, value) in [
        (SettingKey::MarginTop, "Top", config.margins.top),
        (SettingKey::MarginRight, "Right", config.margins.right),
        (SettingKey::MarginBottom, "Bottom", config.margins.bottom),
        (SettingKey::MarginLeft, "Left", config.margins.left),
    ] {
        add_spin(&margins, state, key, title, "", value, 0, 16_384, 1);
    }
    add_details(&page, "Screen margins", &margins);

    let displays = gtk::Box::new(gtk::Orientation::Vertical, 12);
    populate_output_editor(&displays, state, &config.outputs.entries);
    add_details(&page, "Displays (Wayland)", &displays);
    page
}

fn refresh_output_editor(editor: &gtk::Box, state: &Rc<UiState>) {
    let source = buffer_text(&state.source);
    match ConfigDocument::parse(&source).and_then(|document| document.config()) {
        Ok(config) => {
            while let Some(child) = editor.first_child() {
                editor.remove(&child);
            }
            populate_output_editor(editor, state, &config.outputs.entries);
        }
        Err(error) => show_error(state, &error.to_string()),
    }
}

fn populate_output_editor(editor: &gtk::Box, state: &Rc<UiState>, outputs: &[OutputConfig]) {
    let topology = adw::PreferencesGroup::builder()
        .description("Displays use their preferred mode from left to right. Find connector names with nobox doctor.")
        .build();
    let add_row = adw::ActionRow::builder().title("Connector name").build();
    let connector = gtk::Entry::builder()
        .placeholder_text("eDP-1")
        .width_chars(18)
        .valign(gtk::Align::Center)
        .build();
    let add = gtk::Button::builder()
        .label("Add")
        .valign(gtk::Align::Center)
        .build();
    add_row.add_suffix(&connector);
    add_row.add_suffix(&add);
    add_row.set_activatable_widget(Some(&connector));
    let state_add = Rc::clone(state);
    let editor_add = editor.clone();
    let connector_add = connector.clone();
    add.connect_clicked(move |_| {
        let name = connector_add.text().trim().to_owned();
        if name.is_empty() {
            show_error(&state_add, "Enter an exact connector name first.");
            return;
        }
        let output = OutputConfig {
            name,
            ..OutputConfig::default()
        };
        if apply_output_document(&state_add, |document| document.append_output(&output)) {
            refresh_output_editor(&editor_add, &state_add);
        }
    });
    topology.add(&add_row);

    let enabled = outputs
        .iter()
        .enumerate()
        .filter(|(_, output)| output.enabled)
        .map(|(index, output)| (index, output.name.clone()))
        .collect::<Vec<_>>();
    let labels = std::iter::once("Automatic".to_owned())
        .chain(enabled.iter().map(|(_, name)| name.clone()))
        .collect::<Vec<_>>();
    let label_refs = labels.iter().map(String::as_str).collect::<Vec<_>>();
    let options = gtk::StringList::new(&label_refs);
    let selected = enabled
        .iter()
        .position(|(index, _)| outputs[*index].primary)
        .and_then(|position| u32::try_from(position.saturating_add(1)).ok())
        .unwrap_or(0);
    let primary = adw::ComboRow::builder()
        .title("Primary display")
        .subtitle("Automatic uses the first active display.")
        .model(&options)
        .selected(selected)
        .build();
    primary.set_visible(!enabled.is_empty());
    let enabled = Rc::new(enabled);
    let state_primary = Rc::clone(state);
    let editor_primary = editor.clone();
    primary.connect_selected_notify(move |row| {
        let index = row
            .selected()
            .checked_sub(1)
            .and_then(|position| usize::try_from(position).ok())
            .and_then(|position| enabled.get(position).map(|(index, _)| *index));
        if apply_output_document(&state_primary, |document| {
            document.set_primary_output(index)
        }) {
            refresh_output_editor(&editor_primary, &state_primary);
        }
    });
    topology.add(&primary);
    editor.append(&topology);

    for (index, output) in outputs.iter().enumerate() {
        add_output_group(editor, state, index, output);
    }
}

fn add_output_group(editor: &gtk::Box, state: &Rc<UiState>, index: usize, output: &OutputConfig) {
    let group = adw::PreferencesGroup::builder()
        .title(output.name.as_str())
        .build();

    let enabled = adw::SwitchRow::builder()
        .title("Enable this display")
        .active(output.enabled)
        .build();
    let state_enabled = Rc::clone(state);
    let editor_enabled = editor.clone();
    enabled.connect_active_notify(move |row| {
        let active = row.is_active();
        if apply_output_update(&state_enabled, index, move |output| {
            output.enabled = active;
            if !active {
                output.primary = false;
            }
        }) {
            refresh_output_editor(&editor_enabled, &state_enabled);
        }
    });
    group.add(&enabled);

    let mode_row = adw::ActionRow::builder()
        .title("Mode")
        .subtitle("For example, 1920x1080@60.")
        .build();
    let mode = gtk::Entry::builder()
        .text(
            output
                .mode
                .map_or_else(String::new, |mode| mode.to_string()),
        )
        .placeholder_text("Preferred")
        .width_chars(20)
        .valign(gtk::Align::Center)
        .build();
    mode_row.add_suffix(&mode);
    mode_row.set_activatable_widget(Some(&mode));
    let state_mode = Rc::clone(state);
    mode.connect_changed(move |entry| {
        let text = entry.text();
        let requested = if text.trim().is_empty() {
            None
        } else {
            match text.trim().parse::<OutputModeConfig>() {
                Ok(mode) => Some(mode),
                Err(error) => {
                    show_error(&state_mode, &format!("Invalid display mode: {error}"));
                    return;
                }
            }
        };
        apply_output_update(&state_mode, index, move |output| output.mode = requested);
    });
    group.add(&mode_row);

    let automatic = output.position.is_none();
    let automatic_position = adw::SwitchRow::builder()
        .title("Automatic position")
        .active(automatic)
        .build();
    group.add(&automatic_position);
    let position = output.position.unwrap_or(OutputPosition { x: 0, y: 0 });
    let x = output_position_row("Horizontal position (px)", position.x, automatic);
    let y = output_position_row("Vertical position (px)", position.y, automatic);
    group.add(&x);
    group.add(&y);
    let state_automatic = Rc::clone(state);
    let x_automatic = x.clone();
    let y_automatic = y.clone();
    automatic_position.connect_active_notify(move |row| {
        let automatic = row.is_active();
        let position = (!automatic).then(|| OutputPosition {
            x: x_automatic.value().round() as i32,
            y: y_automatic.value().round() as i32,
        });
        if apply_output_update(&state_automatic, index, move |output| {
            output.position = position;
        }) {
            x_automatic.set_visible(!automatic);
            y_automatic.set_visible(!automatic);
        }
    });
    let state_x = Rc::clone(state);
    x.connect_value_notify(move |row| {
        let value = row.value().round() as i32;
        apply_output_update(&state_x, index, move |output| {
            if let Some(position) = output.position.as_mut() {
                position.x = value;
            }
        });
    });
    let state_y = Rc::clone(state);
    y.connect_value_notify(move |row| {
        let value = row.value().round() as i32;
        apply_output_update(&state_y, index, move |output| {
            if let Some(position) = output.position.as_mut() {
                position.y = value;
            }
        });
    });

    let transforms = gtk::StringList::new(&[
        "Normal",
        "Rotate 90°",
        "Rotate 180°",
        "Rotate 270°",
        "Flip",
        "Flip and rotate 90°",
        "Flip and rotate 180°",
        "Flip and rotate 270°",
    ]);
    let transform = adw::ComboRow::builder()
        .title("Orientation")
        .model(&transforms)
        .selected(output_transform_index(output.transform))
        .build();
    let state_transform = Rc::clone(state);
    transform.connect_selected_notify(move |row| {
        let Some(transform) = output_transform_at(row.selected()) else {
            return;
        };
        apply_output_update(&state_transform, index, move |output| {
            output.transform = transform;
        });
    });
    group.add(&transform);

    let scale = adw::SpinRow::with_range(0.5, 8.0, 1.0 / 120.0);
    scale.set_title("Scale");
    scale.set_subtitle("1 means 100%.");
    scale.set_digits(3);
    scale.set_value(output.scale.factor());
    let state_scale = Rc::clone(state);
    scale.connect_value_notify(move |row| {
        let units = (row.value() * 120.0).round() as u16;
        let Some(scale) = OutputScale::from_units(units) else {
            return;
        };
        apply_output_update(&state_scale, index, move |output| output.scale = scale);
    });
    group.add(&scale);

    let remove_row = adw::ActionRow::builder()
        .title("Remove connector rule")
        .subtitle("Restores automatic settings.")
        .build();
    let remove = gtk::Button::builder()
        .label("Remove")
        .css_classes(["destructive-action"])
        .valign(gtk::Align::Center)
        .build();
    remove_row.add_suffix(&remove);
    let state_remove = Rc::clone(state);
    let editor_remove = editor.clone();
    remove.connect_clicked(move |_| {
        if apply_output_document(&state_remove, |document| document.remove_output(index)) {
            refresh_output_editor(&editor_remove, &state_remove);
        }
    });
    group.add(&remove_row);
    editor.append(&group);
}

fn output_position_row(title: &str, value: i32, automatic: bool) -> adw::SpinRow {
    let row = adw::SpinRow::with_range(-1_000_000.0, 1_000_000.0, 1.0);
    row.set_title(title);
    row.set_value(f64::from(value));
    row.set_visible(!automatic);
    row
}

const fn output_transform_index(transform: OutputTransform) -> u32 {
    match transform {
        OutputTransform::Normal => 0,
        OutputTransform::Rotate90 => 1,
        OutputTransform::Rotate180 => 2,
        OutputTransform::Rotate270 => 3,
        OutputTransform::Flipped => 4,
        OutputTransform::Flipped90 => 5,
        OutputTransform::Flipped180 => 6,
        OutputTransform::Flipped270 => 7,
    }
}

const fn output_transform_at(index: u32) -> Option<OutputTransform> {
    match index {
        0 => Some(OutputTransform::Normal),
        1 => Some(OutputTransform::Rotate90),
        2 => Some(OutputTransform::Rotate180),
        3 => Some(OutputTransform::Rotate270),
        4 => Some(OutputTransform::Flipped),
        5 => Some(OutputTransform::Flipped90),
        6 => Some(OutputTransform::Flipped180),
        7 => Some(OutputTransform::Flipped270),
        _ => None,
    }
}

fn build_appearance_page(state: &Rc<UiState>, config: &Config) -> gtk::Box {
    let page = page_box();
    let preview_group = adw::PreferencesGroup::builder().title("Preview").build();
    preview_group.add(&state.preview);
    page.append(&preview_group);

    let geometry = adw::PreferencesGroup::builder()
        .title("Window frame")
        .build();
    add_spin(
        &geometry,
        state,
        SettingKey::BorderWidth,
        "Border width (px)",
        "",
        config.theme.border_width,
        0,
        64,
        1,
    );
    add_spin(
        &geometry,
        state,
        SettingKey::TitlebarHeight,
        "Titlebar height (px)",
        "Use 0 to hide the titlebar.",
        config.theme.titlebar_height,
        0,
        128,
        1,
    );
    add_spin(
        &geometry,
        state,
        SettingKey::TitlePadding,
        "Title padding (px)",
        "",
        config.theme.title_padding,
        0,
        64,
        1,
    );
    add_text(
        &geometry,
        state,
        "X11 font",
        "Core font name or XLFD pattern.",
        &config.theme.font,
        |text| SettingValue::Text(text.to_owned()),
        SettingKey::Font,
    );
    add_alignment(&geometry, state, config.theme.title_alignment);
    page.append(&geometry);

    let palette = adw::PreferencesGroup::new();
    for (key, title, color) in [
        (
            SettingKey::ActiveBorder,
            "Active border",
            config.theme.active_border,
        ),
        (
            SettingKey::InactiveBorder,
            "Inactive border",
            config.theme.inactive_border,
        ),
        (
            SettingKey::UrgentBorder,
            "Urgent border",
            config.theme.urgent_border,
        ),
        (
            SettingKey::ActiveTitlebar,
            "Active titlebar",
            config.theme.active_titlebar,
        ),
        (
            SettingKey::InactiveTitlebar,
            "Inactive titlebar",
            config.theme.inactive_titlebar,
        ),
        (
            SettingKey::UrgentTitlebar,
            "Urgent titlebar",
            config.theme.urgent_titlebar,
        ),
        (SettingKey::TitleText, "Title text", config.theme.title_text),
        (
            SettingKey::MinimizeButton,
            "Minimize button",
            config.theme.minimize_button,
        ),
        (
            SettingKey::MaximizeButton,
            "Maximize button",
            config.theme.maximize_button,
        ),
        (
            SettingKey::CloseButton,
            "Close button",
            config.theme.close_button,
        ),
        (
            SettingKey::ButtonGlyph,
            "Button glyph",
            config.theme.button_glyph,
        ),
    ] {
        add_color(&palette, state, key, title, color);
    }
    add_details(&page, "Window colors", &palette);
    page
}

fn build_panel_page(state: &Rc<UiState>, config: &Config) -> gtk::Box {
    let page = page_box();
    let panel = adw::PreferencesGroup::builder().title("Panel").build();
    add_switch(
        &panel,
        state,
        SettingKey::PanelEnabled,
        "Show panel",
        "",
        config.panel.enabled,
    );
    add_panel_position(&panel, state, config.panel.position);
    add_spin(
        &panel,
        state,
        SettingKey::PanelHeight,
        "Height (px)",
        "",
        config.panel.height,
        20,
        96,
        1,
    );
    page.append(&panel);

    let layout = adw::PreferencesGroup::new();
    panel_components::add_panel_components(&page, state, &config.panel);
    add_spin(
        &layout,
        state,
        SettingKey::PanelPadding,
        "Outer padding (px)",
        "",
        config.panel.padding,
        0,
        48,
        1,
    );
    add_spin(
        &layout,
        state,
        SettingKey::PanelSpacing,
        "Item spacing (px)",
        "",
        config.panel.spacing,
        0,
        32,
        1,
    );
    add_details(&page, "Panel spacing", &layout);

    let tasks = adw::PreferencesGroup::builder().title("Tasks").build();
    add_panel_task_scope(&tasks, state, config.panel.task_scope);
    add_spin(
        &tasks,
        state,
        SettingKey::PanelTaskMaxWidth,
        "Maximum button width (px)",
        "",
        config.panel.task_max_width,
        80,
        512,
        4,
    );
    page.append(&tasks);

    let clock = adw::PreferencesGroup::builder().title("Clock").build();
    add_text(
        &clock,
        state,
        "Time format",
        "For example, %H:%M for 24-hour time or %I:%M %p for 12-hour time.",
        &config.panel.clock_format,
        |text| SettingValue::Text(text.to_owned()),
        SettingKey::PanelClockFormat,
    );
    page.append(&clock);

    add_panel_launcher_editor(&page, state, &config.panel.launchers);

    let colors = adw::PreferencesGroup::new();
    add_color(
        &colors,
        state,
        SettingKey::PanelBackground,
        "Background",
        config.panel.background,
    );
    add_color(
        &colors,
        state,
        SettingKey::PanelForeground,
        "Text",
        config.panel.foreground,
    );
    add_color(
        &colors,
        state,
        SettingKey::PanelActiveBackground,
        "Active item",
        config.panel.active_background,
    );
    add_color(
        &colors,
        state,
        SettingKey::PanelUrgentBackground,
        "Urgent task",
        config.panel.urgent_background,
    );
    add_details(&page, "Panel colors", &colors);
    page
}

fn add_panel_task_scope(group: &adw::PreferencesGroup, state: &Rc<UiState>, scope: PanelTaskScope) {
    let options = gtk::StringList::new(&["Current desktop", "All desktops"]);
    let row = adw::ComboRow::builder()
        .title("Show windows from")
        .model(&options)
        .selected(match scope {
            PanelTaskScope::CurrentWorkspace => 0,
            PanelTaskScope::AllWorkspaces => 1,
        })
        .build();
    let state = Rc::clone(state);
    row.connect_selected_notify(move |row| {
        let value = match row.selected() {
            0 => "current_workspace",
            1 => "all_workspaces",
            _ => return,
        };
        apply_setting(
            &state,
            SettingKey::PanelTaskScope,
            SettingValue::Text(value.to_owned()),
        );
    });
    group.add(&row);
}

fn add_panel_launcher_editor(page: &gtk::Box, state: &Rc<UiState>, configured: &[String]) {
    let catalog = ApplicationCatalog::discover();
    let application_count = catalog.application_count();
    let unknown = configured
        .iter()
        .filter(|desktop_id| catalog.find(desktop_id).is_none())
        .cloned()
        .collect::<Vec<_>>();
    let launchers = Rc::new(RefCell::new(configured.to_vec()));
    let group = adw::PreferencesGroup::new();

    let store = gio::ListStore::new::<glib::BoxedAnyObject>();
    for application in catalog.into_applications() {
        store.append(&glib::BoxedAnyObject::new(ApplicationChoice::from(
            application,
        )));
    }
    let filter_state = Rc::new(RefCell::new(ApplicationFilter::default()));
    let filter_values = Rc::clone(&filter_state);
    let filter = gtk::CustomFilter::new(move |object| {
        object
            .downcast_ref::<glib::BoxedAnyObject>()
            .is_some_and(|object| {
                filter_values
                    .borrow()
                    .matches(&object.borrow::<ApplicationChoice>())
            })
    });
    let filtered = gtk::FilterListModel::new(Some(store), Some(filter.clone()));
    filtered.set_incremental(true);
    let selection = gtk::NoSelection::new(Some(filtered));
    let list = gtk::ListView::new(
        Some(selection),
        Some(panel_launcher_factory(state, Rc::clone(&launchers))),
    );
    list.set_single_click_activate(false);

    let search = gtk::SearchEntry::builder()
        .placeholder_text("Name or desktop ID")
        .hexpand(true)
        .build();
    let search_row = adw::ActionRow::builder().title("Find apps").build();
    search_row.add_suffix(&search);
    search_row.set_activatable_widget(Some(&search));
    group.add(&search_row);
    search.connect_search_changed(move |entry| {
        let mut values = filter_state.borrow_mut();
        values.query.clear();
        append_folded(&mut values.query, entry.text().as_str());
        values.query.pop();
        drop(values);
        filter.changed(gtk::FilterChange::Different);
    });

    if application_count == 0 {
        group.add(
            &adw::ActionRow::builder()
                .title("No installed apps found")
                .build(),
        );
    } else {
        group.add(
            &gtk::ScrolledWindow::builder()
                .hscrollbar_policy(gtk::PolicyType::Never)
                .min_content_height(160)
                .max_content_height(280)
                .propagate_natural_height(true)
                .has_frame(true)
                .child(&list)
                .build(),
        );
    }
    add_unknown_entries(&group, "Unavailable launchers", &unknown);
    add_details(page, "App launchers", &group);
}

fn panel_launcher_factory(
    state: &Rc<UiState>,
    launchers: Rc<RefCell<Vec<String>>>,
) -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();
    let state_setup = Rc::clone(state);
    let launchers_setup = Rc::clone(&launchers);
    factory.connect_setup(move |_, object| {
        let Some(list_item) = object.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        let check = gtk::CheckButton::builder()
            .valign(gtk::Align::Center)
            .build();
        let icon = gtk::Image::builder()
            .pixel_size(32)
            .valign(gtk::Align::Center)
            .build();
        let title = gtk::Label::builder()
            .xalign(0.0)
            .hexpand(true)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .build();
        let subtitle = gtk::Label::builder()
            .xalign(0.0)
            .hexpand(true)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .css_classes(["caption", "dim-label"])
            .build();
        let labels = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(2)
            .hexpand(true)
            .build();
        labels.append(&title);
        labels.append(&subtitle);
        let badge = gtk::Label::builder()
            .label("User installed")
            .valign(gtk::Align::Center)
            .css_classes(["caption", "accent"])
            .build();
        let row = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(12)
            .margin_top(8)
            .margin_end(12)
            .margin_bottom(8)
            .margin_start(12)
            .build();
        row.append(&check);
        row.append(&icon);
        row.append(&labels);
        row.append(&badge);
        list_item.set_child(Some(&row));

        let item = list_item.downgrade();
        let state = Rc::clone(&state_setup);
        let launchers = Rc::clone(&launchers_setup);
        check.connect_toggled(move |check| {
            let Some(list_item) = item.upgrade() else {
                return;
            };
            let Some(object) = list_item.item().and_downcast::<glib::BoxedAnyObject>() else {
                return;
            };
            let choice = object.borrow::<ApplicationChoice>();
            let selected = launchers
                .borrow()
                .iter()
                .any(|desktop_id| desktop_id == &choice.desktop_id);
            if selected == check.is_active() {
                return;
            }
            let mut requested = launchers.borrow().clone();
            if check.is_active() {
                requested.push(choice.desktop_id.clone());
            } else {
                requested.retain(|desktop_id| desktop_id != &choice.desktop_id);
            }
            let Some(updated) = apply_panel_launcher_edit(&state, requested) else {
                check.set_active(selected);
                return;
            };
            *launchers.borrow_mut() = updated;
        });
    });
    factory.connect_bind(move |_, object| {
        let Some(list_item) = object.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        let Some(object) = list_item.item().and_downcast::<glib::BoxedAnyObject>() else {
            return;
        };
        let choice = object.borrow::<ApplicationChoice>();
        let Some((check, icon, title, subtitle, badge)) = application_row(list_item) else {
            return;
        };
        title.set_label(&choice.name);
        subtitle.set_label(&format!(
            "{} · {}",
            choice.category.title(),
            choice.desktop_id
        ));
        if let Some(icon_name) = choice.icon.as_deref() {
            if Path::new(icon_name).is_absolute() {
                icon.set_from_file(Some(Path::new(icon_name)));
            } else {
                icon.set_icon_name(Some(icon_name));
            }
        } else {
            icon.set_icon_name(Some("application-x-executable-symbolic"));
        }
        badge.set_visible(choice.user_installed);
        check.set_active(
            launchers
                .borrow()
                .iter()
                .any(|desktop_id| desktop_id == &choice.desktop_id),
        );
        check.set_tooltip_text(Some("Show this application in the panel"));
    });
    factory
}

fn apply_panel_launcher_edit(state: &Rc<UiState>, launchers: Vec<String>) -> Option<Vec<String>> {
    let source = buffer_text(&state.source);
    let result = ConfigDocument::parse(&source).and_then(|mut document| {
        document.set(
            SettingKey::PanelLaunchers,
            SettingValue::TextList(launchers),
        )?;
        let launchers = document.config()?.panel.launchers;
        Ok((document, launchers))
    });
    match result {
        Ok((document, launchers)) => {
            accept_document(state, document);
            Some(launchers)
        }
        Err(error) => {
            show_error(state, &error.to_string());
            None
        }
    }
}

fn add_panel_position(group: &adw::PreferencesGroup, state: &Rc<UiState>, position: PanelPosition) {
    let options = gtk::StringList::new(&["Top", "Bottom"]);
    let selected = match position {
        PanelPosition::Top => 0,
        PanelPosition::Bottom => 1,
    };
    let row = adw::ComboRow::builder()
        .title("Position")
        .model(&options)
        .selected(selected)
        .build();
    let state = Rc::clone(state);
    row.connect_selected_notify(move |row| {
        let value = match row.selected() {
            0 => "top",
            1 => "bottom",
            _ => return,
        };
        apply_setting(
            &state,
            SettingKey::PanelPosition,
            SettingValue::Text(value.to_owned()),
        );
    });
    group.add(&row);
}

/// The agent seat: whether one exists, how it behaves, and who holds a grant.
fn build_agent_page(state: &Rc<UiState>, config: &Config) -> gtk::Box {
    let page = page_box();
    let seat = adw::PreferencesGroup::builder().title("Access").build();
    add_switch(
        &seat,
        state,
        SettingKey::AgentEnabled,
        "Enable agent access",
        "Companions need permission to observe or control your desktop.",
        config.agent.enabled,
    );
    add_agent_policy(&seat, state, config.agent.policy);
    add_spin(
        &seat,
        state,
        SettingKey::AgentSuppressionMs,
        "Pause agent input (ms)",
        "After you type or click.",
        config.agent.suppression_ms,
        0,
        60_000,
        50,
    );
    add_text(
        &seat,
        state,
        "Pause or resume all agents",
        "",
        &config.agent.kill_chord.to_string(),
        |text| SettingValue::Text(text.to_owned()),
        SettingKey::AgentKillChord,
    );
    page.append(&seat);

    let grants = adw::PreferencesGroup::builder()
        .title("Companion permissions")
        .description("Removing a grant revokes access when you apply changes.")
        .build();
    let rows: Rc<RefCell<Vec<gtk::Widget>>> = Rc::new(RefCell::new(Vec::new()));
    populate_grants(&grants, state, &rows);
    page.append(&grants);
    add_agent_launch_editor(&page, state, &config.agent.launch);

    let privacy = adw::PreferencesGroup::builder()
        .title("Window privacy")
        .description("Set agent_visibility in the config file to hide windows or their titles.")
        .build();
    let hidden: Vec<String> = config
        .applications
        .iter()
        .filter_map(|rule| {
            let visibility = rule.settings.agent_visibility?;
            if matches!(visibility, nobox_config::AgentVisibility::Visible) {
                return None;
            }
            let matcher = &rule.matcher;
            let subject = matcher
                .class
                .clone()
                .or_else(|| matcher.name.clone())
                .or_else(|| matcher.title.clone())
                .unwrap_or_else(|| "matching windows".to_owned());
            Some(format!("{subject}: {visibility:?}").to_lowercase())
        })
        .collect();
    if hidden.is_empty() {
        privacy.add(
            &adw::ActionRow::builder()
                .title("No window privacy rules")
                .build(),
        );
    } else {
        for entry in hidden {
            privacy.add(&adw::ActionRow::builder().title(&entry).build());
        }
    }
    page.append(&privacy);
    page
}

fn add_agent_launch_editor(page: &gtk::Box, state: &Rc<UiState>, launch: &AgentLaunchConfig) {
    let launch_state = Rc::new(RefCell::new(launch.clone()));
    let policy = adw::PreferencesGroup::builder()
        .title("App launching")
        .description("Only companions with launch permission can start apps.")
        .build();
    let modes = gtk::StringList::new(&["None", "Selected apps only", "All except selected apps"]);
    let mode = adw::ComboRow::builder()
        .title("Apps agents may start")
        .model(&modes)
        .selected(launch_policy_index(launch.policy))
        .build();
    policy.add(&mode);

    let user_entries = adw::SwitchRow::builder()
        .title("Allow user-installed apps")
        .subtitle("Allows launchers from your writable applications directory.")
        .active(launch.user_entries)
        .build();
    mode.bind_property("selected", &user_entries, "visible")
        .transform_to(|_, selected: u32| Some(selected != 0))
        .sync_create()
        .build();
    policy.add(&user_entries);

    page.append(&policy);

    let picker = Rc::new(ApplicationPicker::new(state, Rc::clone(&launch_state)));
    picker.set_policy(launch.policy);
    page.append(&picker.group);

    let state_mode = Rc::clone(state);
    let launch_mode = Rc::clone(&launch_state);
    let picker_changed = Rc::clone(&picker);
    mode.connect_selected_notify(move |row| {
        let Some(selected) = launch_policy_from_index(row.selected()) else {
            return;
        };
        let current = launch_mode.borrow().policy;
        if selected == current {
            return;
        }
        let Some(updated) = apply_agent_launch_edit(&state_mode, |document| {
            document.set_agent_launch_policy(selected)
        }) else {
            row.set_selected(launch_policy_index(current));
            return;
        };
        *launch_mode.borrow_mut() = updated;
        picker_changed.set_policy(selected);
    });

    let state_user = Rc::clone(state);
    let launch_user = Rc::clone(&launch_state);
    user_entries.connect_active_notify(move |row| {
        let enabled = row.is_active();
        let current = launch_user.borrow().user_entries;
        if enabled == current {
            return;
        }
        let Some(updated) = apply_agent_launch_edit(&state_user, |document| {
            document.set_agent_launch_user_entries(enabled)
        }) else {
            row.set_active(current);
            return;
        };
        *launch_user.borrow_mut() = updated;
    });
}

fn populate_application_picker(
    group: &adw::PreferencesGroup,
    state: &Rc<UiState>,
    launch_state: Rc<RefCell<AgentLaunchConfig>>,
) -> (gtk::ListView, gtk::NoSelection) {
    let catalog = ApplicationCatalog::discover();
    let application_count = catalog.application_count();
    let launch = launch_state.borrow();
    let unknown_allow = unknown_entries(&launch.allow, &catalog);
    let unknown_deny = unknown_entries(&launch.deny, &catalog);
    drop(launch);
    let store = gio::ListStore::new::<glib::BoxedAnyObject>();
    for application in catalog.into_applications() {
        store.append(&glib::BoxedAnyObject::new(ApplicationChoice::from(
            application,
        )));
    }

    let filter_state = Rc::new(RefCell::new(ApplicationFilter::default()));
    let filter_values = Rc::clone(&filter_state);
    let filter = gtk::CustomFilter::new(move |object| {
        let Some(object) = object.downcast_ref::<glib::BoxedAnyObject>() else {
            return false;
        };
        filter_values
            .borrow()
            .matches(&object.borrow::<ApplicationChoice>())
    });
    let filtered = gtk::FilterListModel::new(Some(store), Some(filter.clone()));
    filtered.set_incremental(true);
    let selection = gtk::NoSelection::new(Some(filtered));
    let factory = application_factory(state, launch_state);
    let list = gtk::ListView::new(Some(selection.clone()), Some(factory));
    list.set_single_click_activate(false);

    let search = gtk::SearchEntry::builder()
        .placeholder_text("Name or desktop ID")
        .hexpand(true)
        .build();
    let search_row = adw::ActionRow::builder().title("Search").build();
    search_row.add_suffix(&search);
    search_row.set_activatable_widget(Some(&search));
    group.add(&search_row);
    let filter_search = filter.clone();
    let state_search = Rc::clone(&filter_state);
    search.connect_search_changed(move |entry| {
        let mut values = state_search.borrow_mut();
        values.query.clear();
        append_folded(&mut values.query, entry.text().as_str());
        values.query.pop();
        drop(values);
        filter_search.changed(gtk::FilterChange::Different);
    });

    let mut category_titles = Vec::with_capacity(APPLICATION_CATEGORIES.len().saturating_add(1));
    category_titles.push("All categories");
    category_titles.extend(
        APPLICATION_CATEGORIES
            .iter()
            .map(|category| category.title()),
    );
    let categories = gtk::StringList::new(&category_titles);
    let category = adw::ComboRow::builder()
        .title("Category")
        .model(&categories)
        .build();
    group.add(&category);
    let filter_category = filter;
    let state_category = filter_state;
    category.connect_selected_notify(move |row| {
        state_category.borrow_mut().category = category_from_index(row.selected());
        filter_category.changed(gtk::FilterChange::Different);
    });

    if application_count == 0 {
        group.add(
            &adw::ActionRow::builder()
                .title("No installed apps found")
                .build(),
        );
    } else {
        let scrolled = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .min_content_height(180)
            .max_content_height(280)
            .propagate_natural_height(true)
            .has_frame(true)
            .child(&list)
            .build();
        group.add(&scrolled);
    }
    add_unknown_entries(group, "Allowed but currently unavailable", &unknown_allow);
    add_unknown_entries(group, "Blocked but currently unavailable", &unknown_deny);

    (list, selection)
}

fn application_factory(
    state: &Rc<UiState>,
    launch_state: Rc<RefCell<AgentLaunchConfig>>,
) -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();
    let state_setup = Rc::clone(state);
    let launch_setup = Rc::clone(&launch_state);
    factory.connect_setup(move |_, object| {
        let Some(list_item) = object.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        let check = gtk::CheckButton::builder()
            .valign(gtk::Align::Center)
            .build();
        let icon = gtk::Image::builder()
            .pixel_size(32)
            .valign(gtk::Align::Center)
            .build();
        let title = gtk::Label::builder()
            .xalign(0.0)
            .hexpand(true)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .build();
        let subtitle = gtk::Label::builder()
            .xalign(0.0)
            .hexpand(true)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .css_classes(["caption", "dim-label"])
            .build();
        let labels = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(2)
            .hexpand(true)
            .build();
        labels.append(&title);
        labels.append(&subtitle);
        let badge = gtk::Label::builder()
            .label("User installed")
            .valign(gtk::Align::Center)
            .css_classes(["caption", "accent"])
            .build();
        let row = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(12)
            .margin_top(8)
            .margin_end(12)
            .margin_bottom(8)
            .margin_start(12)
            .build();
        row.append(&check);
        row.append(&icon);
        row.append(&labels);
        row.append(&badge);
        list_item.set_child(Some(&row));

        let item = list_item.downgrade();
        let state = Rc::clone(&state_setup);
        let launch = Rc::clone(&launch_setup);
        check.connect_toggled(move |check| {
            let Some(list_item) = item.upgrade() else {
                return;
            };
            let Some(object) = list_item.item().and_downcast::<glib::BoxedAnyObject>() else {
                return;
            };
            let choice = object.borrow::<ApplicationChoice>();
            let selected = is_launch_selected(&launch.borrow(), &choice.desktop_id);
            if selected == check.is_active() {
                return;
            }
            let requested = check.is_active();
            let Some(updated) = apply_agent_launch_edit(&state, |document| {
                document.set_agent_launch_selection(&choice.desktop_id, requested)
            }) else {
                check.set_active(selected);
                return;
            };
            *launch.borrow_mut() = updated;
        });
    });
    let launch_bind = launch_state;
    factory.connect_bind(move |_, object| {
        let Some(list_item) = object.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        let Some(object) = list_item.item().and_downcast::<glib::BoxedAnyObject>() else {
            return;
        };
        let choice = object.borrow::<ApplicationChoice>();
        let Some((check, icon, title, subtitle, badge)) = application_row(list_item) else {
            return;
        };
        title.set_label(&choice.name);
        subtitle.set_label(&format!(
            "{} · {}",
            choice.category.title(),
            choice.desktop_id
        ));
        if let Some(icon_name) = choice.icon.as_deref() {
            if Path::new(icon_name).is_absolute() {
                icon.set_from_file(Some(Path::new(icon_name)));
            } else {
                icon.set_icon_name(Some(icon_name));
            }
        } else {
            icon.set_icon_name(Some("application-x-executable-symbolic"));
        }
        badge.set_visible(choice.user_installed);
        check.set_active(is_launch_selected(
            &launch_bind.borrow(),
            &choice.desktop_id,
        ));
        check.set_tooltip_text(Some(match launch_bind.borrow().policy {
            LaunchPolicy::AllowListed => "Allow this application",
            LaunchPolicy::AllowInstalled => "Block this application",
            LaunchPolicy::Deny => "Application launching is disabled",
        }));
    });
    factory
}

fn application_row(
    list_item: &gtk::ListItem,
) -> Option<(
    gtk::CheckButton,
    gtk::Image,
    gtk::Label,
    gtk::Label,
    gtk::Label,
)> {
    let row = list_item.child()?.downcast::<gtk::Box>().ok()?;
    let check = row.first_child()?.downcast::<gtk::CheckButton>().ok()?;
    let icon = check.next_sibling()?.downcast::<gtk::Image>().ok()?;
    let labels = icon.next_sibling()?.downcast::<gtk::Box>().ok()?;
    let title = labels.first_child()?.downcast::<gtk::Label>().ok()?;
    let subtitle = title.next_sibling()?.downcast::<gtk::Label>().ok()?;
    let badge = labels.next_sibling()?.downcast::<gtk::Label>().ok()?;
    Some((check, icon, title, subtitle, badge))
}

fn apply_agent_launch_edit(
    state: &Rc<UiState>,
    edit: impl FnOnce(&mut ConfigDocument) -> Result<(), nobox_config::ConfigDocumentError>,
) -> Option<AgentLaunchConfig> {
    let source = buffer_text(&state.source);
    let result = ConfigDocument::parse(&source).and_then(|mut document| {
        edit(&mut document)?;
        let launch = document.config()?.agent.launch;
        Ok((document, launch))
    });
    match result {
        Ok((document, launch)) => {
            accept_document(state, document);
            Some(launch)
        }
        Err(error) => {
            show_error(state, &error.to_string());
            None
        }
    }
}

fn launch_policy_index(policy: LaunchPolicy) -> u32 {
    match policy {
        LaunchPolicy::Deny => 0,
        LaunchPolicy::AllowListed => 1,
        LaunchPolicy::AllowInstalled => 2,
    }
}

fn launch_policy_from_index(index: u32) -> Option<LaunchPolicy> {
    match index {
        0 => Some(LaunchPolicy::Deny),
        1 => Some(LaunchPolicy::AllowListed),
        2 => Some(LaunchPolicy::AllowInstalled),
        _ => None,
    }
}

fn category_from_index(index: u32) -> Option<ApplicationCategory> {
    let index = usize::try_from(index).ok()?.checked_sub(1)?;
    APPLICATION_CATEGORIES.get(index).copied()
}

fn is_launch_selected(launch: &AgentLaunchConfig, desktop_id: &str) -> bool {
    match launch.policy {
        LaunchPolicy::Deny => false,
        LaunchPolicy::AllowListed => launch.allow.iter().any(|entry| entry == desktop_id),
        LaunchPolicy::AllowInstalled => launch.deny.iter().any(|entry| entry == desktop_id),
    }
}

fn unknown_entries(entries: &[String], catalog: &ApplicationCatalog) -> Vec<String> {
    entries
        .iter()
        .filter(|entry| catalog.find(entry).is_none())
        .cloned()
        .collect()
}

fn add_unknown_entries(group: &adw::PreferencesGroup, title: &str, entries: &[String]) {
    if entries.is_empty() {
        return;
    }
    group.add(
        &adw::ActionRow::builder()
            .title(title)
            .subtitle(format!(
                "Preserved in configuration: {}",
                entries.join(", ")
            ))
            .build(),
    );
}

fn append_folded(output: &mut String, value: &str) {
    output.extend(value.chars().flat_map(char::to_lowercase));
    output.push('\0');
}

/// Rebuilds the grant list from the document currently being edited.
fn populate_grants(
    group: &adw::PreferencesGroup,
    state: &Rc<UiState>,
    rows: &Rc<RefCell<Vec<gtk::Widget>>>,
) {
    for row in rows.borrow_mut().drain(..) {
        group.remove(&row);
    }
    let Ok(config) = ConfigDocument::parse(&buffer_text(&state.source)).and_then(|document| {
        let config = document.config()?;
        Ok(config)
    }) else {
        return;
    };
    if config.agent.grants.is_empty() {
        let row = adw::ActionRow::builder()
            .title("No saved permissions")
            .build();
        group.add(&row);
        rows.borrow_mut().push(row.upcast());
        return;
    }
    for (index, grant) in config.agent.grants.iter().enumerate() {
        let capabilities = grant
            .capabilities
            .iter()
            .map(|capability| capability.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let scope = if grant.scope.is_some() {
            " (limited to matching windows)"
        } else {
            ""
        };
        let title = if grant.label.is_empty() {
            grant.executable.display().to_string()
        } else {
            grant.label.clone()
        };
        let row = adw::ActionRow::builder()
            .title(&title)
            .subtitle(format!(
                "{}\n{capabilities}{scope}",
                grant.executable.display()
            ))
            .build();
        let remove = gtk::Button::builder()
            .icon_name("user-trash-symbolic")
            .tooltip_text("Remove this grant")
            .valign(gtk::Align::Center)
            .css_classes(["flat"])
            .build();
        let state_remove = Rc::clone(state);
        let group_remove = group.clone();
        let rows_remove = Rc::clone(rows);
        remove.connect_clicked(move |_| {
            remove_grant(&state_remove, index);
            populate_grants(&group_remove, &state_remove, &rows_remove);
        });
        row.add_suffix(&remove);
        group.add(&row);
        rows.borrow_mut().push(row.upcast());
    }
}

fn remove_grant(state: &Rc<UiState>, index: usize) {
    let source = buffer_text(&state.source);
    let result = ConfigDocument::parse(&source).and_then(|mut document| {
        document.remove_agent_grant(index)?;
        Ok(document)
    });
    match result {
        Ok(document) => accept_document(state, document),
        Err(error) => show_error(state, &error.to_string()),
    }
}

fn add_agent_policy(group: &adw::PreferencesGroup, state: &Rc<UiState>, policy: AgentPolicy) {
    let options = gtk::StringList::new(&["Deny", "Ask"]);
    let selected = match policy {
        AgentPolicy::Deny => 0,
        AgentPolicy::Ask => 1,
    };
    let row = adw::ComboRow::builder()
        .title("New companion requests")
        .model(&options)
        .selected(selected)
        .build();
    let state = Rc::clone(state);
    row.connect_selected_notify(move |row| {
        let value = match row.selected() {
            0 => "deny",
            1 => "ask",
            _ => return,
        };
        apply_setting(
            &state,
            SettingKey::AgentPolicy,
            SettingValue::Text(value.to_owned()),
        );
    });
    group.add(&row);
}

fn build_advanced_page(state: &Rc<UiState>) -> gtk::Box {
    let page = page_box();
    let heading = gtk::Label::builder()
        .label(state.path.to_string_lossy())
        .selectable(true)
        .wrap(true)
        .xalign(0.0)
        .css_classes(["heading"])
        .build();
    let text = gtk::TextView::builder()
        .buffer(&state.source)
        .monospace(true)
        .top_margin(16)
        .right_margin(16)
        .bottom_margin(16)
        .left_margin(16)
        .wrap_mode(gtk::WrapMode::None)
        .build();
    let scrolled = gtk::ScrolledWindow::builder()
        .hexpand(true)
        .vexpand(true)
        .has_frame(true)
        .child(&text)
        .build();
    page.append(&heading);
    page.append(&scrolled);
    page
}

fn add_switch(
    group: &adw::PreferencesGroup,
    state: &Rc<UiState>,
    key: SettingKey,
    title: &str,
    subtitle: &str,
    active: bool,
) {
    let row = adw::SwitchRow::builder()
        .title(title)
        .subtitle(subtitle)
        .active(active)
        .build();
    let state = Rc::clone(state);
    row.connect_active_notify(move |row| {
        apply_setting(&state, key, SettingValue::Boolean(row.is_active()));
    });
    group.add(&row);
}

#[allow(clippy::too_many_arguments)]
fn add_spin(
    group: &adw::PreferencesGroup,
    state: &Rc<UiState>,
    key: SettingKey,
    title: &str,
    subtitle: &str,
    current: u32,
    minimum: u32,
    maximum: u32,
    step: u32,
) -> adw::SpinRow {
    let row = adw::SpinRow::with_range(f64::from(minimum), f64::from(maximum), f64::from(step));
    row.set_title(title);
    row.set_subtitle(subtitle);
    row.set_value(f64::from(current));
    let state = Rc::clone(state);
    row.connect_value_notify(move |row| {
        if state.synchronizing.get() {
            return;
        }
        let rounded = row.value().round();
        if (0.0..=f64::from(u32::MAX)).contains(&rounded) {
            apply_setting(&state, key, SettingValue::Integer(rounded as u32));
        }
    });
    group.add(&row);
    row
}

fn add_text(
    group: &adw::PreferencesGroup,
    state: &Rc<UiState>,
    title: &str,
    subtitle: &str,
    current: &str,
    convert: impl Fn(&str) -> SettingValue + 'static,
    key: SettingKey,
) -> gtk::Entry {
    let row = adw::ActionRow::builder()
        .title(title)
        .subtitle(subtitle)
        .build();
    let entry = gtk::Entry::builder()
        .text(current)
        .width_chars(16)
        .valign(gtk::Align::Center)
        .build();
    row.add_suffix(&entry);
    row.set_activatable_widget(Some(&entry));
    let state = Rc::clone(state);
    entry.connect_changed(move |entry| {
        apply_setting(&state, key, convert(entry.text().as_str()));
    });
    group.add(&row);
    entry
}

fn add_alignment(group: &adw::PreferencesGroup, state: &Rc<UiState>, alignment: TitleAlignment) {
    let options = gtk::StringList::new(&["Left", "Center", "Right"]);
    let selected = match alignment {
        TitleAlignment::Left => 0,
        TitleAlignment::Center => 1,
        TitleAlignment::Right => 2,
    };
    let row = adw::ComboRow::builder()
        .title("Title alignment")
        .model(&options)
        .selected(selected)
        .build();
    let state = Rc::clone(state);
    row.connect_selected_notify(move |row| {
        let value = match row.selected() {
            0 => "left",
            1 => "center",
            2 => "right",
            _ => return,
        };
        apply_setting(
            &state,
            SettingKey::TitleAlignment,
            SettingValue::Text(value.to_owned()),
        );
    });
    group.add(&row);
}

fn add_color(
    group: &adw::PreferencesGroup,
    state: &Rc<UiState>,
    key: SettingKey,
    title: &str,
    color: RgbColor,
) {
    let row = adw::ActionRow::builder().title(title).build();
    let dialog = gtk::ColorDialog::builder()
        .title(format!("Choose {title}"))
        .with_alpha(false)
        .build();
    let button = gtk::ColorDialogButton::builder()
        .dialog(&dialog)
        .rgba(&rgb_to_rgba(color))
        .valign(gtk::Align::Center)
        .build();
    row.add_suffix(&button);
    row.set_activatable_widget(Some(&button));
    let state = Rc::clone(state);
    button.connect_rgba_notify(move |button| {
        apply_setting(&state, key, SettingValue::Text(rgba_to_hex(&button.rgba())));
    });
    group.add(&row);
}

fn apply_setting(state: &Rc<UiState>, key: SettingKey, value: SettingValue) {
    let source = buffer_text(&state.source);
    let result = ConfigDocument::parse(&source).and_then(|mut document| {
        document.set(key, value)?;
        Ok(document)
    });
    match result {
        Ok(document) => accept_document(state, document),
        Err(error) => show_error(state, &error.to_string()),
    }
}

fn apply_workspace_count(state: &Rc<UiState>, count: u32) -> Option<WorkspaceConfig> {
    let source = buffer_text(&state.source);
    let result = ConfigDocument::parse(&source).and_then(|mut document| {
        document.set_workspace_count(count)?;
        let workspace = document.config()?.workspaces;
        Ok((document, workspace))
    });
    match result {
        Ok((document, workspace)) => {
            accept_document(state, document);
            Some(workspace)
        }
        Err(error) => {
            show_error(state, &error.to_string());
            None
        }
    }
}

fn apply_output_update(
    state: &Rc<UiState>,
    index: usize,
    edit: impl FnOnce(&mut OutputConfig),
) -> bool {
    apply_output_document(state, move |document| {
        let mut output = document
            .config()?
            .outputs
            .entries
            .get(index)
            .cloned()
            .ok_or(nobox_config::ConfigDocumentError::OutputEntryNotFound(
                index,
            ))?;
        edit(&mut output);
        document.set_output(index, &output)
    })
}

fn apply_output_document(
    state: &Rc<UiState>,
    edit: impl FnOnce(&mut ConfigDocument) -> Result<(), nobox_config::ConfigDocumentError>,
) -> bool {
    let source = buffer_text(&state.source);
    let result = ConfigDocument::parse(&source).and_then(|mut document| {
        edit(&mut document)?;
        Ok(document)
    });
    match result {
        Ok(document) => {
            accept_document(state, document);
            true
        }
        Err(error) => {
            show_error(state, &error.to_string());
            false
        }
    }
}

fn accept_document(state: &Rc<UiState>, document: ConfigDocument) {
    let source = document.source();
    *state.document.borrow_mut() = document;
    state.synchronizing.set(true);
    state.source.set_text(&source);
    state.synchronizing.set(false);
    state.preview.queue_draw();
    show_status(state, "Unsaved changes", false);
}

fn save(state: &Rc<UiState>) -> Result<(), nobox_config::ConfigDocumentError> {
    let source = buffer_text(&state.source);
    let document = ConfigDocument::parse(&source)?;
    document.save(&state.path)?;
    *state.saved_source.borrow_mut() = source;
    *state.document.borrow_mut() = document;
    let reload = reload_running_session();
    match reload {
        Ok(backend) => {
            show_status(
                state,
                &format!("Saved. Reload requested for the {} session.", backend),
                true,
            );
        }
        Err(error) => show_saved_not_applied(state, &error),
    }
    Ok(())
}

fn reload_running_session() -> Result<BackendKind, String> {
    let wayland = || {
        RunningInstance::discover_unique(BackendKind::Wayland).map_err(|error| error.to_string())
    };
    let x11 = || running_instance(None).map_err(|error| error.to_string());
    let wayland_first = std::env::var_os("WAYLAND_DISPLAY").is_some();
    let (first, second): (_, fn() -> Result<_, _>) = if wayland_first {
        (wayland(), x11)
    } else {
        (x11(), wayland)
    };
    let instance = match first {
        Ok(instance) => instance,
        Err(first_error) => second().map_err(|second_error| {
            format!("no unambiguous Nobox session was found ({first_error}; {second_error})")
        })?,
    };
    let backend = instance.backend();
    instance
        .sender()
        .map_err(|error| error.to_string())?
        .reload()
        .map_err(|error| error.to_string())?;
    Ok(backend)
}

fn buffer_text(buffer: &gtk::TextBuffer) -> String {
    buffer
        .text(&buffer.start_iter(), &buffer.end_iter(), true)
        .to_string()
}

fn show_status(state: &UiState, message: &str, success: bool) {
    state.status.set_tooltip_text(None);
    state.status.set_visible(true);
    state.status.set_label(message);
    state.status.remove_css_class("error");
    state.status.remove_css_class("success");
    state.status.remove_css_class("warning");
    state.status.remove_css_class("dim-label");
    state
        .status
        .add_css_class(if success { "success" } else { "dim-label" });
}

fn show_error(state: &UiState, message: &str) {
    state.status.set_tooltip_text(None);
    state.status.set_visible(true);
    state.status.set_label(&format!("Not saved: {message}"));
    state.status.remove_css_class("dim-label");
    state.status.remove_css_class("success");
    state.status.remove_css_class("warning");
    state.status.add_css_class("error");
}

fn show_saved_not_applied(state: &UiState, message: &str) {
    state.status.set_tooltip_text(None);
    state.status.set_visible(true);
    state
        .status
        .set_label("Saved. Start Nobox or choose Reconfigure to apply changes.");
    state.status.set_tooltip_text(Some(message));
    state.status.remove_css_class("dim-label");
    state.status.remove_css_class("success");
    state.status.remove_css_class("error");
    state.status.add_css_class("warning");
}

fn rgb_to_rgba(color: RgbColor) -> gdk::RGBA {
    let pixel = color.pixel();
    gdk::RGBA::new(
        f32::from(((pixel >> 16) & 0xff) as u8) / 255.0,
        f32::from(((pixel >> 8) & 0xff) as u8) / 255.0,
        f32::from((pixel & 0xff) as u8) / 255.0,
        1.0,
    )
}

fn rgba_to_hex(color: &gdk::RGBA) -> String {
    let channel = |value: f32| (value.clamp(0.0, 1.0) * 255.0).round() as u8;
    format!(
        "#{:02x}{:02x}{:02x}",
        channel(color.red()),
        channel(color.green()),
        channel(color.blue())
    )
}

fn install_preview(state: &Rc<UiState>) {
    let state = Rc::clone(state);
    let preview = state.preview.clone();
    preview.set_draw_func(move |_, context, width, height| {
        let Ok(config) = state.document.borrow().config() else {
            return;
        };
        let theme = config.theme;
        let width = f64::from(width);
        let height = f64::from(height);
        let border = f64::from(theme.border_width.max(1));
        set_source(context, theme.active_border);
        context.rectangle(8.0, 8.0, width - 16.0, height - 42.0);
        let _ = context.fill();
        set_source(context, theme.active_titlebar);
        context.rectangle(
            8.0 + border,
            8.0 + border,
            width - 16.0 - border * 2.0,
            f64::from(theme.titlebar_height.max(28)),
        );
        let _ = context.fill();
        set_source(context, theme.title_text);
        context.select_font_face(
            "monospace",
            gtk::cairo::FontSlant::Normal,
            gtk::cairo::FontWeight::Bold,
        );
        context.set_font_size(13.0);
        context.move_to(22.0, 8.0 + border + 19.0);
        let _ = context.show_text("nobox — focused window");

        let button_size = 13.0;
        let mut x = width - 8.0 - border - 18.0;
        for color in [
            theme.close_button,
            theme.maximize_button,
            theme.minimize_button,
        ] {
            set_source(context, color);
            context.rectangle(x, 8.0 + border + 7.0, button_size, button_size);
            let _ = context.fill();
            x -= 21.0;
        }
        let strip_y = height - 24.0;
        for (offset, border_color, title_color) in [
            (0.0, theme.inactive_border, theme.inactive_titlebar),
            (
                width / 2.0 + 4.0,
                theme.urgent_border,
                theme.urgent_titlebar,
            ),
        ] {
            set_source(context, border_color);
            context.rectangle(offset + 8.0, strip_y, width / 2.0 - 20.0, 16.0);
            let _ = context.fill();
            set_source(context, title_color);
            context.rectangle(offset + 10.0, strip_y + 2.0, width / 2.0 - 24.0, 12.0);
            let _ = context.fill();
        }
    });
}

fn set_source(context: &gtk::cairo::Context, color: RgbColor) {
    let pixel = color.pixel();
    context.set_source_rgb(
        f64::from((pixel >> 16) & 0xff) / 255.0,
        f64::from((pixel >> 8) & 0xff) / 255.0,
        f64::from(pixel & 0xff) / 255.0,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn choice(name: &str, desktop_id: &str, category: ApplicationCategory) -> ApplicationChoice {
        let mut search_key = String::new();
        append_folded(&mut search_key, name);
        append_folded(&mut search_key, desktop_id);
        append_folded(&mut search_key, category.title());
        ApplicationChoice {
            desktop_id: desktop_id.to_owned(),
            name: name.to_owned(),
            icon: None,
            category,
            user_installed: false,
            search_key,
        }
    }

    #[test]
    fn application_filter_matches_name_id_category_and_case() {
        let editor = choice(
            "Élan Editor",
            "org.example.Elan.desktop",
            ApplicationCategory::Development,
        );
        let mut filter = ApplicationFilter::default();
        for query in ["élan", "EXAMPLE", "development"] {
            filter.query.clear();
            append_folded(&mut filter.query, query);
            filter.query.pop();
            assert!(filter.matches(&editor), "query {query:?} should match");
        }
        filter.query = "browser".to_owned();
        assert!(!filter.matches(&editor));
        filter.query.clear();
        filter.category = Some(ApplicationCategory::Office);
        assert!(!filter.matches(&editor));
        filter.category = Some(ApplicationCategory::Development);
        assert!(filter.matches(&editor));
    }

    #[test]
    fn picker_selection_tracks_each_policy_without_conflating_them() {
        let mut launch = AgentLaunchConfig {
            policy: LaunchPolicy::AllowListed,
            allow: vec!["allowed.desktop".to_owned()],
            deny: vec!["blocked.desktop".to_owned()],
            user_entries: false,
        };
        assert!(is_launch_selected(&launch, "allowed.desktop"));
        assert!(!is_launch_selected(&launch, "blocked.desktop"));

        launch.policy = LaunchPolicy::AllowInstalled;
        assert!(!is_launch_selected(&launch, "allowed.desktop"));
        assert!(is_launch_selected(&launch, "blocked.desktop"));

        launch.policy = LaunchPolicy::Deny;
        assert!(!is_launch_selected(&launch, "allowed.desktop"));
        assert!(!is_launch_selected(&launch, "blocked.desktop"));
    }

    #[test]
    fn mode_and_category_indexes_are_exhaustive() {
        for policy in [
            LaunchPolicy::Deny,
            LaunchPolicy::AllowListed,
            LaunchPolicy::AllowInstalled,
        ] {
            assert_eq!(
                launch_policy_from_index(launch_policy_index(policy)),
                Some(policy)
            );
        }
        assert_eq!(launch_policy_from_index(3), None);
        assert_eq!(category_from_index(0), None);
        for (index, category) in APPLICATION_CATEGORIES.iter().copied().enumerate() {
            assert_eq!(
                category_from_index(u32::try_from(index + 1).expect("bounded categories")),
                Some(category)
            );
        }
        assert_eq!(
            category_from_index(
                u32::try_from(APPLICATION_CATEGORIES.len() + 1).expect("bounded categories")
            ),
            None
        );
    }
}
