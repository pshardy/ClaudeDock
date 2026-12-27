// Tauri commands: the typed RPC surface the frontend invokes. Each command is a
// user *intent* (focus this session, …); the backend owns all Win32 / filesystem
// work behind it so the frontend stays a dumb renderer.
//
// Submodules are `pub` so `tauri::generate_handler!` can reach each command at
// its full path (e.g. `commands::focus_window::focus_window`) — the macro needs
// the hidden helper items the `#[tauri::command]` attribute generates alongside
// the function, which a re-export would not carry.

pub mod clipboard;
pub mod dev;
pub mod dismiss_ended;
pub mod file_link;
pub mod focus_window;
pub mod get_sessions;
pub mod get_usage;
pub mod group_menu;
pub mod hooks;
pub mod nav;
pub mod plan;
pub mod recent_projects;
pub mod refresh;
pub mod remote;
pub mod session_menu;
pub mod set_muted;
pub mod set_plan_review;
pub mod set_session_name;
pub mod settings;
pub mod term;
