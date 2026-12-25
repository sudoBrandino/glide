//! Notifications with a button, through WinRT: the ones from the notification area (`tray`) have none.
//!
//! Without a package Windows wants a name for the program that shows them, which is registered for this user. The button
//! works for as long as Glide runs: nothing starts Glide for it.

use crate::ipc::NoticeButton;
use std::sync::Mutex;
use windows::core::{h, w, Interface, Result, HSTRING, PCWSTR};
use windows::Data::Xml::Dom::XmlDocument;
use windows::Foundation::TypedEventHandler;
use windows::Win32::System::Registry::{RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::UI::Notifications::{ToastActivatedEventArgs, ToastDismissalReason, ToastDismissedEventArgs, ToastNotification, ToastNotificationManager, ToastNotifier};

/// Those that are about somebody who has the files here open.
static OPEN: Mutex<Vec<Open>> = Mutex::new(Vec::new());

struct Open {
    /// Their connection.
    id: u64,
    text: String,
    /// The title when it is over.
    after: String,
    _toast: ToastNotification,
}

/// The last ones with another button. A notification that nobody holds has no working button.
static LAST: Mutex<Vec<ToastNotification>> = Mutex::new(Vec::new());
const KEPT: usize = 4;

fn notifier() -> Result<ToastNotifier> {
    if super::packaged::is_packaged() {
        return ToastNotificationManager::CreateToastNotifier();
    }
    let name: Vec<u16> = "Glide\0".encode_utf16().collect();
    // SAFETY: the text ends with a 0, which its length counts, and lives through the call.
    unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, w!(r"Software\Classes\AppUserModelId\Glide.App"), w!("DisplayName"), REG_SZ.0, Some(name.as_ptr().cast()), (name.len() * 2) as u32) }.ok()?;
    ToastNotificationManager::CreateToastNotifierWithId(h!("Glide.App"))
}

fn press(b: &NoticeButton) {
    match b {
        NoticeButton::Disconnect { id, .. } => super::glide_app::end_files(*id),
        // Only ever a folder, which Explorer shows. Nothing is run.
        NoticeButton::Show { dir } if dir.is_dir() => {
            let f = HSTRING::from(dir.as_path());
            // SAFETY: both texts end with a 0 and live through the call.
            unsafe { ShellExecuteW(None, w!("explore"), PCWSTR(f.as_ptr()), None, None, SW_SHOWNORMAL) };
        }
        NoticeButton::Show { .. } => {}
    }
}

/// Names come from other computers: only ever text here.
fn xml(title: &str, text: &str, button: Option<&str>) -> String {
    let t = |s: &str| -> String {
        s.chars()
            .filter(|c| !c.is_control())
            .map(|c| match c {
                '&' => "&amp;".into(),
                '<' => "&lt;".into(),
                '>' => "&gt;".into(),
                '"' => "&quot;".into(),
                c => c.to_string(),
            })
            .collect()
    };
    let (title, text) = (t(title), t(text));
    let actions = button.map(|b| format!("<actions><action content=\"{}\" arguments=\"do\" activationType=\"foreground\"/></actions>", t(b))).unwrap_or_default();
    format!("<toast><visual><binding template=\"ToastGeneric\"><text>{title}</text><text>{text}</text></binding></visual>{actions}</toast>")
}

/// The ones of `OPEN` have tags of their own, so that another one can take their place.
fn tag(t: &ToastNotification, id: u64) -> Result<()> {
    t.SetGroup(h!("files"))?;
    t.SetTag(&HSTRING::from(id.to_string()))
}

/// A notification with this button.
fn toast(title: &str, text: &str, button: Option<NoticeButton>) -> Result<ToastNotification> {
    let doc = XmlDocument::new()?;
    doc.LoadXml(&HSTRING::from(xml(title, text, button.as_ref().map(|b| b.label()))))?;
    let toast = ToastNotification::CreateToastNotification(&doc)?;
    toast.Activated(&TypedEventHandler::new(move |_, args: windows::core::Ref<'_, windows::core::IInspectable>| {
        // A click beside the button only opens Glide.
        match args.as_ref().and_then(|a| a.cast::<ToastActivatedEventArgs>().ok()).and_then(|a| a.Arguments().ok()) {
            Some(a) if a == "do" => button.iter().for_each(press),
            _ => super::glide_app::show_from_notice(),
        }
        Ok(())
    }))?;
    Ok(toast)
}

fn keep(toast: ToastNotification) {
    let mut l = LAST.lock().unwrap();
    if l.len() == KEPT {
        l.remove(0);
    }
    l.push(toast);
}

/// Shows a notification with this button.
pub fn show(title: &str, text: &str, button: NoticeButton) -> Result<()> {
    let t = toast(title, text, Some(button.clone()))?;
    let NoticeButton::Disconnect { id, after } = button else {
        notifier()?.Show(&t)?;
        keep(t);
        return Ok(());
    };
    tag(&t, id)?;
    // Somebody who closed it doesn't want to see it again.
    t.Dismissed(&TypedEventHandler::new(move |_, args: windows::core::Ref<'_, ToastDismissedEventArgs>| {
        if args.as_ref().is_some_and(|a| a.Reason() == Ok(ToastDismissalReason::UserCanceled)) {
            OPEN.lock().unwrap().retain(|o| o.id != id);
        }
        Ok(())
    }))?;
    notifier()?.Show(&t)?;
    OPEN.lock().unwrap().push(Open { id, text: text.into(), after, _toast: t });
    Ok(())
}

/// Connections that aren't among these are over. Their notifications say so, without a button, for somebody who comes
/// back to this computer later.
pub fn only(ids: &[u64]) {
    let over: Vec<_> = OPEN.lock().unwrap().extract_if(.., |o| !ids.contains(&o.id)).collect();
    for o in over {
        let change = || -> Result<()> {
            let t = toast(&o.after, &o.text, None)?;
            tag(&t, o.id)?;
            t.SetSuppressPopup(true)?;
            notifier()?.Show(&t)?;
            keep(t);
            Ok(())
        };
        if let Err(e) = change() {
            crate::viewer_log!("a notification couldn't be changed: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_only_text() {
        let x = xml("<b>\"Mac\"</b> & co\u{7}", "t", Some("Show"));
        assert!(!xml("a", "b", None).contains("action"));
        assert!(x.contains("<text>&lt;b&gt;&quot;Mac&quot;&lt;/b&gt; &amp; co</text><text>t</text>"), "{x}");
        XmlDocument::new().unwrap().LoadXml(&HSTRING::from(x)).unwrap();
    }
}
