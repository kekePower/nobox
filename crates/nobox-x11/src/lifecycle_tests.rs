//! Resource lifetime regressions on a disposable X server.

use super::*;

fn fixture() -> Result<(WindowManager, RustConnection), X11Error> {
    let display = env::var("NOBOX_TEST_X11_DISPLAY").expect("private test display");
    let (owner, _) = x11rb::connect(Some(&display))?;
    let mut config = Config::default();
    config.agent.enabled = true;
    let manager = WindowManager::connect(Some(&display), config)?;
    assert!(manager.agent_seat.is_some());

    Ok((manager, owner))
}

fn client_window(owner: &RustConnection, root: Window) -> Result<Window, X11Error> {
    let window = owner.generate_id()?;
    owner
        .create_window(
            COPY_DEPTH_FROM_PARENT,
            window,
            root,
            0,
            0,
            100,
            100,
            0,
            WindowClass::INPUT_OUTPUT,
            0,
            &CreateWindowAux::new(),
        )?
        .check()?;
    Ok(window)
}

#[test]
#[ignore = "runs under x11-client-lifetime on a private display"]
fn unmanage_retires_records_even_without_a_shadow() -> Result<(), X11Error> {
    let (mut manager, owner) = fixture()?;
    for stop_seat in [false, true] {
        let window = client_window(&owner, manager.root)?;
        let id = client_id(window);
        manager.manage(window, true)?;
        manager
            .agent_state
            .observe_client(id, AgentClientVisibility::Hidden, |_| false);
        manager.agent_state.touch(id);
        if stop_seat {
            manager.sync_agent_events();
            assert!(manager.agent_shadow.contains_key(&id));
            manager.stop_agent_seat();
            assert_eq!(
                manager.agent_state.visibility(id),
                AgentClientVisibility::Hidden
            );
        }
        assert!(!manager.agent_shadow.contains_key(&id));
        manager.unmanage(window, true)?;
        assert_eq!(
            manager.agent_state.visibility(id),
            AgentClientVisibility::Visible
        );
        assert_eq!(
            manager.agent_state.generation(id),
            nobox_agent_wire::Generation::FIRST
        );
        owner.destroy_window(window)?.check()?;
    }
    Ok(())
}

#[test]
#[ignore = "runs under x11-client-lifetime on a private display"]
fn failed_pixmap_setup_releases_the_redirect() -> Result<(), X11Error> {
    let (manager, owner) = fixture()?;
    if manager.composite_version.is_none() {
        return Ok(());
    }
    let window = client_window(&owner, manager.root)?;
    // An unmapped window permits redirect, but has no named pixmap yet.
    let mode = x11rb::protocol::composite::Redirect::AUTOMATIC;
    manager
        .connection
        .composite_redirect_window(window, mode)?
        .check()?;
    manager
        .connection
        .composite_unredirect_window(window, mode)?
        .check()?;
    assert!(
        manager
            .capture_drawable(
                AgentSessionId::new(1),
                window,
                Geometry::new(0, 0, 100, 100),
                (0, 0),
                true,
                None
            )
            .is_err()
    );
    assert!(
        manager
            .connection
            .composite_unredirect_window(window, mode)?
            .check()
            .is_err()
    );
    Ok(())
}

#[test]
#[ignore = "runs under x11-client-lifetime on a private display"]
fn resize_edges_follow_a_live_decoration_change() -> Result<(), X11Error> {
    let (mut manager, owner) = fixture()?;
    let window = client_window(&owner, manager.root)?;
    // No decorations at map time. Restoring them must install working resize edges.
    let motif = manager.atoms._MOTIF_WM_HINTS;
    owner
        .change_property32(
            x11rb::protocol::xproto::PropMode::REPLACE,
            window,
            motif,
            motif,
            &[MOTIF_FLAG_DECORATIONS, 0, 0, 0, 0],
        )?
        .check()?;
    manager.manage(window, true)?;
    let id = client_id(window);
    assert!(manager.frames[&id].resize_handles.is_none());
    owner.delete_property(window, motif)?.check()?;
    manager.refresh_client_policy(window)?;
    let handles = manager.frames[&id].resize_handles.expect("resize edges");
    for handle in handles {
        assert_eq!(
            manager
                .connection
                .get_window_attributes(handle.window)?
                .reply()?
                .map_state,
            MapState::VIEWABLE
        );
    }

    manager.unmanage(window, true)?;
    Ok(())
}

#[test]
#[ignore = "runs under x11-client-lifetime on a private display"]
fn failed_binding_rollback_releases_the_new_font() -> Result<(), X11Error> {
    let (mut manager, owner) = fixture()?;
    // A competing hotkey owner prevents both the new grabs and their rollback.
    let &(key, modifiers) = manager.key_bindings.children.keys().next().unwrap();
    let modifiers = ModMask::from(modifiers);
    manager
        .connection
        .ungrab_key(key, manager.root, modifiers)?
        .check()?;
    owner
        .grab_key(
            false,
            manager.root,
            modifiers,
            key,
            GrabMode::ASYNC,
            GrabMode::ASYNC,
        )?
        .check()?;
    let mut config = manager.config.clone();
    config.theme.font = "6x13".to_owned();
    assert_ne!(config.theme.font, manager.config.theme.font);
    assert!(
        matches!(manager.reload_config(config), Err(X11Error::Reply(ReplyError::X11Error(error))) if error.error_kind == ErrorKind::Access)
    );
    // Query on the manager connection so earlier cleanup requests run first.
    let resources = manager
        .connection
        .res_query_client_resources(manager.support_window)?
        .reply()?;
    let font = resources
        .types
        .iter()
        .find(|ty| ty.resource_type == u32::from(AtomEnum::FONT))
        .unwrap();
    assert_eq!(font.count, 1);
    Ok(())
}
