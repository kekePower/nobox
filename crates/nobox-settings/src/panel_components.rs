//! Panel order and visibility, including layouts saved by older Settings versions.

use super::{UiState, accept_document, add_details, buffer_text, show_error};
use adw::prelude::*;
use nobox_config::{
    ConfigDocument, ConfigDocumentError, PanelConfig, PanelItem, SettingKey, SettingValue,
};
use std::rc::Rc;

const COMPONENTS: [(PanelItem, &str); 5] = [
    (PanelItem::Launchers, "App launchers"),
    (PanelItem::Workspaces, "Desktop buttons"),
    (PanelItem::Tasks, "Window buttons"),
    (PanelItem::Spacer, "Flexible space"),
    (PanelItem::Clock, "Clock"),
];

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Change {
    Show(bool),
    Earlier,
    Later,
}

fn visibility(panel: &PanelConfig, item: PanelItem) -> Option<(SettingKey, bool)> {
    match item {
        PanelItem::Workspaces => Some((SettingKey::PanelShowWorkspaces, panel.show_workspaces)),
        PanelItem::Tasks => Some((SettingKey::PanelShowTasks, panel.show_tasks)),
        PanelItem::Clock => Some((SettingKey::PanelShowClock, panel.show_clock)),
        PanelItem::Launchers | PanelItem::Spacer => None,
    }
}

pub(super) fn edit(
    document: &mut ConfigDocument,
    item: PanelItem,
    change: Change,
) -> Result<(), ConfigDocumentError> {
    let panel = document.config()?.panel;
    let index = panel.items.iter().position(|entry| *entry == item);
    let flag = visibility(&panel, item);
    let mut items = panel.items;
    match change {
        Change::Show(show) => {
            if let Some((key, _)) = flag {
                document.set(key, SettingValue::Boolean(show))?;
            }
            if show && index.is_none() {
                items.push(item);
            } else if !show && flag.is_none() {
                items.retain(|entry| *entry != item);
            } else {
                return Ok(());
            }
        }
        Change::Earlier | Change::Later => {
            let Some(index) = index else { return Ok(()) };
            let other = match change {
                Change::Earlier => index.saturating_sub(1),
                _ => (index + 1).min(items.len() - 1),
            };
            items.swap(index, other);
        }
    }
    document.set(
        SettingKey::PanelItems,
        SettingValue::TextList(items.iter().map(|item| item.as_str().to_owned()).collect()),
    )
}

pub(super) fn add_panel_components(page: &gtk::Box, state: &Rc<UiState>, panel: &PanelConfig) {
    let list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["boxed-list"])
        .build();
    populate(&list, state, panel, None);
    add_details(page, "Panel components", &list);
}

fn populate(
    list: &gtk::ListBox,
    state: &Rc<UiState>,
    panel: &PanelConfig,
    focus: Option<(PanelItem, Change)>,
) {
    while let Some(row) = list.first_child() {
        list.remove(&row);
    }
    let mut components = COMPONENTS;
    components.sort_by_key(|(item, _)| {
        panel
            .items
            .iter()
            .position(|entry| entry == item)
            .unwrap_or(usize::MAX)
    });
    for (item, title) in components {
        let index = panel.items.iter().position(|entry| *entry == item);
        let flag = visibility(panel, item);
        let shown = index.is_some() && flag.is_none_or(|(_, visible)| visible);
        let row = adw::ActionRow::builder().title(title).build();
        let check = gtk::CheckButton::builder()
            .active(shown)
            .tooltip_text(format!("Show {title}"))
            .build();
        check.update_property(&[gtk::accessible::Property::Label(title)]);
        row.add_prefix(&check);
        row.set_activatable_widget(Some(&check));
        list.append(&row);
        if focus.is_some_and(|(target, _)| target == item) {
            check.grab_focus();
        }
        let weak = list.downgrade();
        let state_toggle = Rc::clone(state);
        check.connect_toggled(move |check| {
            if let Some(list) = weak.upgrade() {
                apply(&list, &state_toggle, item, Change::Show(check.is_active()));
            }
        });
        for (change, icon, direction, enabled) in [
            (
                Change::Earlier,
                "go-up-symbolic",
                "earlier",
                index.is_some_and(|i| i > 0),
            ),
            (
                Change::Later,
                "go-down-symbolic",
                "later",
                index.is_some_and(|i| i + 1 < panel.items.len()),
            ),
        ] {
            let button = gtk::Button::builder()
                .icon_name(icon)
                .valign(gtk::Align::Center)
                .tooltip_text(format!("Move {title} {direction}"))
                .sensitive(enabled)
                .css_classes(["flat"])
                .build();
            row.add_suffix(&button);
            if enabled && focus.is_some_and(|(target, action)| target == item && action == change) {
                button.grab_focus();
            }
            let weak = list.downgrade();
            let state = Rc::clone(state);
            button.connect_clicked(move |_| {
                if let Some(list) = weak.upgrade() {
                    apply(&list, &state, item, change);
                }
            });
        }
    }
}

fn apply(list: &gtk::ListBox, state: &Rc<UiState>, item: PanelItem, change: Change) {
    let result = ConfigDocument::parse(&buffer_text(&state.source)).and_then(|mut document| {
        edit(&mut document, item, change)?;
        Ok(document)
    });
    match result {
        Ok(document) => accept_document(state, document),
        Err(error) => show_error(state, &error.to_string()),
    }
    if let Ok(config) = state.document.borrow().config() {
        populate(list, state, &config.panel, Some((item, change)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_components_keep_their_slot_and_missing_components_can_be_added() {
        let mut doc =
            ConfigDocument::parse("[panel]\nitems = ['clock', 'spacer']\nshow_tasks = false\n")
                .unwrap();
        edit(&mut doc, PanelItem::Clock, Change::Show(false)).unwrap();
        edit(&mut doc, PanelItem::Tasks, Change::Show(true)).unwrap();
        edit(&mut doc, PanelItem::Tasks, Change::Earlier).unwrap();
        edit(&mut doc, PanelItem::Spacer, Change::Show(false)).unwrap();
        let panel = doc.config().unwrap().panel;
        assert_eq!(panel.items, [PanelItem::Clock, PanelItem::Tasks]);
        assert!(!panel.show_clock);
        assert!(panel.show_tasks);
        edit(&mut doc, PanelItem::Clock, Change::Show(true)).unwrap();
        assert_eq!(doc.config().unwrap().panel.items, panel.items);
    }
}
