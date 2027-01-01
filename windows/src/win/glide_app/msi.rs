//! Windows Installer replaces the files. Only the running user's Glide can
//! safely decide when and where to start their replacement.
use super::*;

const INSTALLER: PCWSTR = w!(r"SOFTWARE\Glide\Installer");
const RESTART: &str = "GLIDE_MSI_RESTART";

pub(super) fn product(exe: &Path) -> Option<String> {
    if !msi_installed(exe) {
        return None;
    }
    registry_string(HKEY_LOCAL_MACHINE, INSTALLER, w!("ProductCode"))
}

pub(super) fn ready() -> bool {
    registry_dword(HKEY_LOCAL_MACHINE, INSTALLER, w!("Ready")) == Some(1)
}

/// Each process uses its own normal exit path. An orphaned host has no app
/// to ask it to quit, and another copy may be on the same user's pipe.
pub(crate) fn on_uninstall(close: impl FnOnce() + Send + 'static) {
    let Ok(exe) = std::env::current_exe() else { return };
    if !msi_installed(&exe) {
        return;
    }
    std::thread::spawn(move || loop {
        let removing = registry_dword(HKEY_LOCAL_MACHINE, INSTALLER, w!("Removing"));
        if removing.is_some_and(|t| crate::update::now().abs_diff(u64::from(t)) < 30) && msi_installed(&exe) {
            // The installer may be running as SYSTEM or a different administrator.
            // Leave the saved choices intact for the next start if removal fails.
            *REMOVING.lock().unwrap_or_else(|e| e.into_inner()) = true;
            if let Err(e) = sync_signin_with(&exe, false) {
                crate::viewer_log!("uninstall: {e}");
            }
            close();
            return;
        }
        std::thread::sleep(Duration::from_secs(1));
    });
}

/// A hint to the new process, never authority to exit the old one.
pub(super) fn restarting() -> bool {
    let restart = std::env::var_os(RESTART).is_some();
    std::env::remove_var(RESTART);
    restart
}

pub(super) fn request(name: &[u16]) -> bool {
    let Ok(c) = pipe::connect(2000) else { return false };
    let hello = Msg::Hello { v: ipc::VERSION, role: Role::Launch, pid: std::process::id(), id: None, version: env!("CARGO_PKG_VERSION").into() };
    matches!(
        c.send(&hello).and_then(|_| c.send(&Msg::HandOver {})).and_then(|_| c.read_one(20000)),
        Ok(Msg::HandOverReply { accepted: true, busy: false })
    ) && switch::wait_for_exit(name)
}

/// Run off the UI thread. ProductCode also distinguishes same-version major
/// upgrades. A missing marker, an incomplete install or a rollback is no signal.
pub(super) fn watch() {
    on_uninstall(|| {
        state().quitting = true;
        switch::complete();
    });
    let Some(original) = app().product.as_ref() else { return };
    if !switch::user_context() {
        return;
    }
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_secs(5));
        let exe = &app().exe;
        let Some(current) = product(exe).filter(|p| p != original) else { continue };
        {
            let st = state();
            if !st.msi_retry.due(&current, Instant::now()) || !switch::idle(&st) || !ready() {
                continue;
            }
        }
        let Some(version) = crate::update::version_of(exe) else { continue };
        let installed = registry_string(HKEY_LOCAL_MACHINE, INSTALLER, w!("Version"));
        if installed.as_deref() != version.split('-').next() || !migrate::msi_version_ready(crate::update::running(), &version) {
            continue;
        }
        let mut st = state();
        if st.replacement.as_mut().is_some_and(|(_, p)| matches!(p.try_wait(), Ok(None))) {
            continue;
        }
        if !migrate::msi_handover(original, product(exe).as_deref(), &current, ready(), switch::idle(&st)) {
            continue;
        }
        let mut cmd = switch::launch(exe);
        if st.windows == 0 {
            cmd.arg(app_args::BACKGROUND_FLAG);
        }
        // Keep the handle under the same lock as answer, even for a fast child.
        st.msi_retry.tried(&current, Instant::now());
        match cmd.env(RESTART, "1").spawn() {
            Ok(child) => st.replacement = Some((current, child)),
            Err(e) => crate::viewer_log!("couldn't start the installed Glide: {e}"),
        }
    });
}

/// Only the child we just started can request this handover. Keep the old
/// window and supervisor if startup failed or the host declined to stop.
pub(super) fn answer(c: &Conn) -> bool {
    let ours = state().replacement.as_mut().is_some_and(|(_, p)| p.id() == c.peer_pid && matches!(p.try_wait(), Ok(None)));
    if !ours {
        return false;
    }
    let current = product(&app().exe);
    let checked = state().replacement.as_ref().is_some_and(|(code, _)| Some(code) == current.as_ref());
    if !checked || !ready() || !switch::reserve() {
        let _ = c.send(&Msg::HandOverReply { accepted: false, busy: true });
        return true;
    }
    let accepted = retire_host() && ready() && product(&app().exe) == current;
    let sent = c.send(&Msg::HandOverReply { accepted, busy: !accepted });
    if accepted && sent.is_ok() {
        switch::complete();
    }
    switch::resume();
    true
}

fn retire_host() -> bool {
    let (conn, owned) = {
        let st = state();
        let Some(c) = &st.agent_conn else { return st.agent.is_none() };
        (c.clone(), st.agent.as_ref().is_some_and(|a| a.child.id() == c.peer_pid))
    };
    // After an app crash the host reconnects, without a Child handle.
    if !owned && !pipe::process_exe_path(conn.peer_pid).is_ok_and(|p| crate::setup::same_path(&p, &app().exe)) {
        return false;
    }
    if conn.send(&Msg::HandOver {}).is_err() {
        return false;
    }
    // Even a very slow host is never killed for an upgrade.
    let end = Instant::now() + Duration::from_secs(10);
    while Instant::now() < end {
        if (!owned && conn.is_closed()) || (owned && state().agent.as_mut().is_some_and(|a| matches!(a.child.try_wait(), Ok(Some(_))))) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}
