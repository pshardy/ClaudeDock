// Raise a Windows toast we fully own — tagged with our AUMID (see win_identity)
// so Windows attributes it to "ClaudeDock" with our icon, and carrying a
// protocol-activation launch arg so clicking it focuses the session.
//
// We hand-build the toast XML (rather than use a helper crate) for one reason:
// to set `launch="claudedock://focus/<session_id>"` with
// `activationType="protocol"`. On click, Windows ShellExecutes that URI; the
// claudedock:// scheme (registered in win_identity) routes back to our running
// instance via tauri-plugin-single-instance, which focuses the window. Protocol
// activation needs nothing retained on our side — no COM activator, no live
// notification object — so it also works from Action Center and cold starts.
//
// Threading: the WinRT activation factory resolves on the calling thread's COM
// apartment. The crate-less call still needs an apartment; a thread that makes a
// COM call without initializing one joins the process implicit MTA. So we show
// from a short-lived spawned thread (never the webview's STA main thread, which
// would fault on the cross-apartment call). Show() hands the toast to the system
// out-of-process, so it persists after the thread exits.

use std::path::Path;
use windows::core::HSTRING;
use windows::Data::Xml::Dom::XmlDocument;
use windows::UI::Notifications::{ToastNotification, ToastNotificationManager};

/// Spawn a thread that raises a toast for `aumid`, whose click focuses
/// `session_id`. Returns immediately; failures are logged from the worker.
pub fn show(aumid: &'static str, session_id: &str, title: &str, body: &str) -> Result<(), String> {
    let aumid = aumid.to_string();
    let session_id = session_id.to_string();
    let title = title.to_string();
    let body = body.to_string();
    let icon = super::win_identity::icon_path().map(|p| p.to_path_buf());

    std::thread::spawn(move || {
        if let Err(e) = build_and_show(&aumid, &session_id, &title, &body, icon.as_deref()) {
            crate::logging::log(&format!("NOTIFY winrt error: {e}"));
        }
    });
    Ok(())
}

fn build_and_show(
    aumid: &str,
    session_id: &str,
    title: &str,
    body: &str,
    icon: Option<&Path>,
) -> Result<(), String> {
    let xml = toast_xml(session_id, title, body, icon);
    let doc = XmlDocument::new().map_err(|e| e.to_string())?;
    doc.LoadXml(&HSTRING::from(&xml)).map_err(|e| e.to_string())?;
    let toast = ToastNotification::CreateToastNotification(&doc).map_err(|e| e.to_string())?;
    let notifier = ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(aumid))
        .map_err(|e| e.to_string())?;
    notifier.Show(&toast).map_err(|e| e.to_string())
}

/// Build the ToastGeneric XML. The `launch` URI is what a click activates.
fn toast_xml(session_id: &str, title: &str, body: &str, icon: Option<&Path>) -> String {
    let launch = xml_attr(&format!("claudedock://focus/{session_id}"));
    let image = icon
        .and_then(file_uri)
        .map(|uri| {
            format!(r#"<image placement="appLogoOverride" hint-crop="circle" src="{}"/>"#, xml_attr(&uri))
        })
        .unwrap_or_default();
    format!(
        r#"<toast launch="{launch}" activationType="protocol">
  <visual>
    <binding template="ToastGeneric">
      <text>{title}</text>
      <text>{body}</text>
      {image}
    </binding>
  </visual>
  <audio src="ms-winsoundevent:Notification.Default"/>
</toast>"#,
        launch = launch,
        title = xml_text(title),
        body = xml_text(body),
        image = image,
    )
}

/// Convert a filesystem path to a `file:///C:/...` URI WinRT will load.
fn file_uri(path: &Path) -> Option<String> {
    let s = path.to_str()?;
    // Forward slashes, and percent-encode spaces (the only char common in
    // Windows user paths that breaks a bare file URI).
    let normalized = s.replace('\\', "/").replace(' ', "%20");
    Some(format!("file:///{normalized}"))
}

/// Escape text content for XML.
fn xml_text(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// Escape an attribute value for XML (text rules plus quotes).
fn xml_attr(s: &str) -> String {
    xml_text(s).replace('"', "&quot;")
}
