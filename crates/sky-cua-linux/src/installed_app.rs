//! Opens an installed application by the ID of its desktop entry.
//!
//! The user's systemd manager starts it, so the application gets the desktop
//! session's own environment and none of this process's limits, and it goes on
//! running when this process or its caller ends.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use sky_cua_platform::diagnostics::{BackendError, BackendErrorCode};
use sky_cua_platform::model::DoctorSessionEnvReport;
use sky_cua_platform::{Env, GRAPHICAL_SESSION_ENV_KEYS, new_snapshot_id};

use crate::session_env::{is_isolated_desktop, systemd_user_environment};
use crate::windowing::LinuxWindowInfo;

/// Longer than any single answer takes on a busy computer.
pub(crate) const STEP_WAIT: Duration = Duration::from_secs(5);
const WINDOW_WAIT: Duration = Duration::from_secs(20);
const WINDOW_POLL: Duration = Duration::from_millis(250);

#[derive(Debug, PartialEq, Eq)]
struct DesktopEntry {
    /// The file's name without `.desktop`, which a Wayland window reports too.
    id: String,
    name: String,
    icon: Option<String>,
    window_class: Option<String>,
    command: Vec<String>,
    directory: Option<String>,
    in_menu: bool,
}

/// Accepts one file name, with or without `.desktop`, and never a path.
pub(crate) fn validate_desktop_id(value: &str) -> Result<(), BackendError> {
    if !value.is_empty()
        && value.len() <= 255
        && !value.starts_with(['.', '-'])
        && !value.contains(['/', '\\'])
        && !value.chars().any(char::is_control)
    {
        return Ok(());
    }
    Err(BackendError::new(
        BackendErrorCode::InvalidRequest,
        format!(
            "{value:?} is not the name of a desktop entry such as org.kde.kate; \
             paths, commands and arguments are not accepted"
        ),
    ))
}

/// The application's window, and whether it was open before the request.
#[derive(Debug, PartialEq)]
pub(crate) struct OpenedApp {
    pub(crate) window: LinuxWindowInfo,
    pub(crate) pid: u32,
    pub(crate) reused: bool,
}

/// Returns the application's open window, or starts the application once and
/// waits for its first one.
pub(crate) async fn open<F>(
    id: &str,
    env: &Env,
    list_windows: impl Fn() -> F,
) -> Result<OpenedApp, BackendError>
where
    F: Future<Output = Result<Vec<LinuxWindowInfo>, BackendError>>,
{
    if is_isolated_desktop(env) {
        return Err(BackendError::new(
            BackendErrorCode::ActionUnsupportedForEnvironment,
            "the isolated desktop opens applications by command with desktop_launch_app",
        ));
    }
    let Some(session) = tokio::task::spawn_blocking(|| {
        systemd_user_environment(&mut DoctorSessionEnvReport::default())
    })
    .await
    .ok()
    .flatten() else {
        return Err(BackendError::new(
            BackendErrorCode::ActionUnsupportedForEnvironment,
            "opening an installed application needs the user's systemd manager",
        ));
    };
    let dirs = application_dirs(&session);
    let entry = menu_entry(find_entry(id, &dirs)?, &dirs);
    let windows = own_windows(
        &entry,
        within(STEP_WAIT, "the window list", list_windows()).await??,
    );
    if !windows.is_empty() {
        let (window, pid) = open_window(&entry, windows, &dirs)?;
        return Ok(OpenedApp {
            window,
            pid,
            reused: true,
        });
    }

    start(&entry, &session, env).await?;
    let deadline = Instant::now() + WINDOW_WAIT;
    let mut unlisted = None;
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        match within(left, "the window list", list_windows()).await {
            Ok(Ok(windows)) => {
                unlisted = None;
                // None was open before, so a name shared with another
                // application means this one now.
                if let Some((window, pid)) = with_pid(own_windows(&entry, windows)) {
                    return Ok(OpenedApp {
                        window,
                        pid,
                        reused: false,
                    });
                }
            }
            Ok(Err(error)) | Err(error) => unlisted = Some(error.message),
        }
        tokio::time::sleep(WINDOW_POLL).await;
    }
    let reason = unlisted.map_or_else(
        || "showed no window of its own".to_string(),
        |error| format!("its window could not be looked for ({error})"),
    );
    Err(BackendError {
        code: "ApplicationWindowMissing",
        message: format!(
            "{} was started, but {reason} within {} s; \
             list the windows before starting it again",
            entry.id,
            WINDOW_WAIT.as_secs()
        ),
    })
}

/// A silent session bus must not hold up the desktop's other requests.
pub(crate) async fn within<T>(
    limit: Duration,
    what: &str,
    answer: impl Future<Output = T>,
) -> Result<T, BackendError> {
    tokio::time::timeout(limit, answer).await.map_err(|_| {
        BackendError::new(
            BackendErrorCode::Internal,
            format!("{what} did not answer within {} s", limit.as_secs_f32()),
        )
    })
}

fn names(reported: &str, own: &str) -> bool {
    reported.eq_ignore_ascii_case(own) || reported.eq_ignore_ascii_case(&format!("{own}.desktop"))
}

fn reports(window: &LinuxWindowInfo, own: &str) -> bool {
    [&window.app_id, &window.wm_class]
        .into_iter()
        .flatten()
        .any(|reported| names(reported, own))
}

/// The windows that report the entry's own name, or its window class if none
/// does.
fn own_windows(entry: &DesktopEntry, windows: Vec<LinuxWindowInfo>) -> Vec<LinuxWindowInfo> {
    let (by_id, others): (Vec<_>, Vec<_>) = windows
        .into_iter()
        .partition(|window| reports(window, &entry.id));
    match &entry.window_class {
        Some(class) if by_id.is_empty() => others
            .into_iter()
            .filter(|window| reports(window, class))
            .collect(),
        _ => by_id,
    }
}

fn with_pid(windows: Vec<LinuxWindowInfo>) -> Option<(LinuxWindowInfo, u32)> {
    windows
        .into_iter()
        .filter_map(|window| window.pid.map(|pid| (window, pid)))
        .max_by_key(|(window, _)| (window.focused, !window.hidden))
}

/// The application's window among those open before the request, unless the
/// desktop leaves open whose it is.
fn open_window(
    entry: &DesktopEntry,
    windows: Vec<LinuxWindowInfo>,
    dirs: &[PathBuf],
) -> Result<(LinuxWindowInfo, u32), BackendError> {
    let unclear = |reason: &str| BackendError {
        code: "ApplicationAmbiguous",
        message: format!(
            "{} may be open already, because {reason}; list the windows and use that one",
            entry.id
        ),
    };
    if let Some(class) = &entry.window_class
        && !windows.iter().any(|window| reports(window, &entry.id))
    {
        let rivals = others_named(class, &entry.id, dirs);
        if !rivals.is_empty() {
            return Err(unclear(&format!(
                "an open window reports {class}, a name shared with {}",
                rivals.join(", ")
            )));
        }
    }
    with_pid(windows).ok_or_else(|| unclear("its open window reports no process"))
}

/// The other entries in the menu whose windows report `class`.
fn others_named(class: &str, id: &str, dirs: &[PathBuf]) -> Vec<String> {
    let mut others = menu_entries(dirs)
        .into_iter()
        .filter(|other| {
            let own_class = other.window_class.as_deref();
            other.id != id
                && (names(class, &other.id) || own_class.is_some_and(|own| names(class, own)))
        })
        .map(|other| other.id)
        .collect::<Vec<_>>();
    others.sort();
    others
}

/// An entry left out of the menu can be a second name of one that is in it,
/// such as com.brave.Browser for brave-browser. Windows report the one in the
/// menu. Different applications can share a generic name such as Fonts, but not
/// the icon too.
fn menu_entry(entry: DesktopEntry, dirs: &[PathBuf]) -> DesktopEntry {
    if entry.in_menu || entry.icon.is_none() {
        return entry;
    }
    let mut same_name = menu_entries(dirs)
        .into_iter()
        .filter(|other| other.name == entry.name && other.icon == entry.icon);
    match (same_name.next(), same_name.next()) {
        (Some(only), None) => only,
        _ => entry,
    }
}

fn menu_entries(dirs: &[PathBuf]) -> Vec<DesktopEntry> {
    let mut seen = HashSet::new();
    dirs.iter()
        .flat_map(std::fs::read_dir)
        .flatten()
        .flatten()
        .filter_map(|file| {
            let name = file.file_name().to_string_lossy().into_owned();
            let id = name.strip_suffix(".desktop")?;
            if !seen.insert(id.to_string()) {
                return None;
            }
            let text = std::fs::read_to_string(file.path()).ok()?;
            parse_entry(id, &file.path(), &text).ok()
        })
        .filter(|entry| entry.in_menu)
        .collect()
}

/// The folders the desktop session itself reads, since this process can have
/// another home.
fn application_dirs(session: &HashMap<String, String>) -> Vec<PathBuf> {
    let set = |key: &str| session.get(key).filter(|value| !value.is_empty());
    let own = set("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| set("HOME").map(|home| Path::new(home).join(".local/share")));
    let shared = set("XDG_DATA_DIRS").map_or("/usr/local/share:/usr/share", String::as_str);
    own.into_iter()
        .chain(std::env::split_paths(shared))
        .map(|dir| dir.join("applications"))
        .collect()
}

/// The first folder that has the entry decides, as it does for a menu. Some
/// names end in `.desktop` themselves, so the name counts as given first.
fn find_entry(given: &str, dirs: &[PathBuf]) -> Result<DesktopEntry, BackendError> {
    for id in [Some(given), given.strip_suffix(".desktop")]
        .into_iter()
        .flatten()
    {
        for dir in dirs {
            let path = dir.join(format!("{id}.desktop"));
            match std::fs::read_to_string(&path) {
                Ok(text) => return parse_entry(id, &path, &text),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(unusable(
                        id,
                        &format!("{} cannot be read: {error}", path.display()),
                    ));
                }
            }
        }
    }
    Err(not_found(given))
}

fn entry_fields(text: &str) -> HashMap<&str, String> {
    text.lines()
        .map(str::trim)
        .skip_while(|line| *line != "[Desktop Entry]")
        .skip(1)
        .take_while(|line| !line.starts_with('['))
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| line.split_once('='))
        .map(|(key, value)| (key.trim(), unescape(value.trim())))
        .collect()
}

fn parse_entry(id: &str, path: &Path, text: &str) -> Result<DesktopEntry, BackendError> {
    let fields = entry_fields(text);
    let field = |key: &str| fields.get(key).filter(|value| !value.is_empty());
    let is_true = |key: &str| field(key).is_some_and(|value| value == "true");

    if is_true("Hidden") {
        return Err(not_found(id));
    }
    if field("Type").is_some_and(|kind| kind != "Application") {
        return Err(unusable(id, "it is not an application"));
    }
    if is_true("Terminal") {
        return Err(unusable(id, "it runs inside a terminal"));
    }
    let name = field("Name").map_or(id, String::as_str).to_string();
    let icon = field("Icon").cloned();
    let command = field("Exec")
        .and_then(|exec| command_line(exec, &name, icon.as_deref(), path))
        .ok_or_else(|| unusable(id, "it has no usable Exec line"))?;
    Ok(DesktopEntry {
        id: id.to_string(),
        name,
        icon,
        window_class: field("StartupWMClass").cloned(),
        command,
        directory: field("Path").cloned(),
        in_menu: !is_true("NoDisplay"),
    })
}

/// The escapes every string value of a desktop entry may have.
fn unescape(value: &str) -> String {
    let mut plain = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(char) = chars.next() {
        if char != '\\' {
            plain.push(char);
            continue;
        }
        match chars.next() {
            Some('s') => plain.push(' '),
            Some('n') => plain.push('\n'),
            Some('t') => plain.push('\t'),
            Some('r') => plain.push('\r'),
            Some('\\') => plain.push('\\'),
            Some(other) => plain.extend(['\\', other]),
            None => plain.push('\\'),
        }
    }
    plain
}

/// Splits `Exec` by its own quoting rules and fills in its field codes. There
/// is never a file or an address to open, so those codes disappear.
fn command_line(exec: &str, name: &str, icon: Option<&str>, path: &Path) -> Option<Vec<String>> {
    let mut command = Vec::new();
    let mut word: Option<String> = None;
    let mut quoted = false;
    let mut chars = exec.chars();
    while let Some(char) = chars.next() {
        match char {
            '"' => {
                quoted = !quoted;
                word.get_or_insert_default();
            }
            '\\' if quoted => word.get_or_insert_default().push(chars.next()?),
            ' ' | '\t' | '\n' if !quoted => command.extend(word.take()),
            '%' => match chars.next()? {
                '%' => word.get_or_insert_default().push('%'),
                'c' => word.get_or_insert_default().push_str(name),
                'k' => word
                    .get_or_insert_default()
                    .push_str(&path.display().to_string()),
                'i' => {
                    if let Some(icon) = icon {
                        command.extend(["--icon".to_string(), icon.to_string()]);
                    }
                }
                _ => {}
            },
            other => word.get_or_insert_default().push(other),
        }
    }
    command.extend(word);
    (!quoted && command.first().is_some_and(|program| !program.is_empty())).then_some(command)
}

async fn start(
    entry: &DesktopEntry,
    session: &HashMap<String, String>,
    env: &Env,
) -> Result<(), BackendError> {
    let mut run = tokio::process::Command::new("systemd-run");
    run.args(run_arguments(entry, session, env))
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    // systemd-run looks up a bare program name itself, in its own PATH.
    if let Some(path) = session.get("PATH") {
        run.env("PATH", path);
    }
    let failed = |reason: &str| BackendError {
        code: "ApplicationLaunchFailed",
        message: format!("{} could not be started: {reason}", entry.id),
    };
    let output = within(STEP_WAIT, "systemd-run", run.output())
        .await
        .map_err(|error| BackendError {
            code: "ApplicationLaunchUncertain",
            message: format!(
                "{}; {} may still start, so list the windows before starting it again",
                error.message, entry.id
            ),
        })?
        .map_err(|error| failed(&error.to_string()))?;
    if output.status.success() {
        return Ok(());
    }
    Err(failed(String::from_utf8_lossy(&output.stderr).trim()))
}

fn run_arguments(
    entry: &DesktopEntry,
    session: &HashMap<String, String>,
    env: &Env,
) -> Vec<String> {
    let random = new_snapshot_id().replace(|char: char| !char.is_ascii_alphanumeric(), "");
    let mut arguments = vec![
        "--user".to_string(),
        "--quiet".into(),
        "--collect".into(),
        // Desktop portals read the application's ID from this name.
        format!(
            "--unit=app-skycua-{}@{random}.service",
            unit_escape(&entry.id)
        ),
        format!("--description={}", entry.name),
        "--slice=app.slice".into(),
        // Reports a program that cannot run at all.
        "--property=Type=exec".into(),
        // A launcher may hand over to another process and end.
        "--property=ExitType=cgroup".into(),
        "--expand-environment=no".into(),
    ];
    if let Some(directory) = &entry.directory {
        arguments.push(format!("--working-directory={directory}"));
    }
    // A manager lacks what the desktop never handed over.
    for key in GRAPHICAL_SESSION_ENV_KEYS.iter().chain(&["XAUTHORITY"]) {
        if !session.contains_key(*key)
            && let Some(value) = env.var_os(key).filter(|value| !value.is_empty())
        {
            arguments.push(format!("--setenv={key}={}", value.to_string_lossy()));
        }
    }
    arguments.push("--".into());
    arguments.extend(entry.command.iter().cloned());
    arguments
}

fn unit_escape(id: &str) -> String {
    id.bytes()
        .map(|byte| match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' | b'.' => char::from(byte).to_string(),
            _ => format!("\\x{byte:02x}"),
        })
        .collect()
}

fn not_found(id: &str) -> BackendError {
    BackendError {
        code: "ApplicationNotFound",
        message: format!("no installed application has the desktop entry {id}.desktop"),
    }
}

fn unusable(id: &str, reason: &str) -> BackendError {
    BackendError {
        code: "ApplicationUnsupported",
        message: format!("{id}.desktop cannot be opened: {reason}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_dir::TestDir;

    fn entry(text: &str) -> Result<DesktopEntry, BackendError> {
        parse_entry("demo-app", Path::new("/apps/demo-app.desktop"), text)
    }

    fn command(exec: &str) -> Vec<String> {
        entry(&format!(
            "[Desktop Entry]\nName=Demo App\nIcon=demo\nExec={exec}\n"
        ))
        .expect("usable entry")
        .command
    }

    fn window(app_id: &str, pid: Option<u32>) -> LinuxWindowInfo {
        LinuxWindowInfo {
            window_id: format!("kwin:{app_id}"),
            title: None,
            app_id: Some(app_id.to_string()),
            wm_class: None,
            pid,
            bounds: None,
            display: None,
            display_intersections: Vec::new(),
            workspace: None,
            focused: false,
            hidden: false,
            client_type: None,
            backend: "test".to_string(),
            terminal: None,
            terminal_target_sessions: Vec::new(),
        }
    }

    #[test]
    fn names_are_accepted_and_paths_are_not() {
        for id in [
            "brave-browser-nightly",
            "org.kde.kate.desktop",
            "Google Photos",
        ] {
            assert!(validate_desktop_id(id).is_ok(), "{id}");
        }
        for id in ["", ".desktop", "../evil", "/usr/bin/true", "-x", "a\nb"] {
            assert_eq!(
                validate_desktop_id(id).unwrap_err().code,
                "InvalidRequest",
                "{id:?}"
            );
        }
    }

    #[test]
    fn exec_lines_lose_their_open_codes_and_keep_their_quoting() {
        assert_eq!(command("/usr/bin/demo %U"), ["/usr/bin/demo"]);
        assert_eq!(
            command(r#"env A=1 demo "two words" "a \\"b\\" \\$HOME" --rate=5%%"#),
            [
                "env",
                "A=1",
                "demo",
                "two words",
                r#"a "b" $HOME"#,
                "--rate=5%"
            ]
        );
        assert_eq!(
            command("demo %i --name %c --from %k"),
            [
                "demo",
                "--icon",
                "demo",
                "--name",
                "Demo App",
                "--from",
                "/apps/demo-app.desktop"
            ]
        );
    }

    #[test]
    fn only_the_entry_itself_counts_and_not_its_actions() {
        let entry = entry(
            "# comment\n[Desktop Entry]\nName=Demo\nName[de]=Anders\nExec=demo %u\n\
             StartupWMClass=Demo-Window\n\n[Desktop Action private]\nName=Private\nExec=demo --private\n",
        )
        .expect("usable entry");
        assert_eq!(entry.name, "Demo");
        assert_eq!(entry.command, ["demo"]);
        assert_eq!(entry.window_class.as_deref(), Some("Demo-Window"));
    }

    #[test]
    fn entries_that_open_no_window_of_their_own_say_why() {
        for (extra, code) in [
            ("Hidden=true", "ApplicationNotFound"),
            ("Terminal=true", "ApplicationUnsupported"),
            ("Type=Link", "ApplicationUnsupported"),
        ] {
            let text = format!("[Desktop Entry]\nExec=demo\n{extra}\n");
            assert_eq!(entry(&text).unwrap_err().code, code, "{extra}");
        }
        assert_eq!(
            entry("[Desktop Entry]\nName=Demo\n").unwrap_err().code,
            "ApplicationUnsupported"
        );
    }

    #[test]
    fn the_sessions_own_folder_comes_before_the_shared_ones() {
        let home = TestDir::new("installed-app-home");
        let shared = TestDir::new("installed-app-shared");
        for (dir, program) in [
            (&home.join(".local/share"), "own"),
            (&shared.to_path_buf(), "shared"),
        ] {
            std::fs::create_dir_all(dir.join("applications")).unwrap();
            std::fs::write(
                dir.join("applications/demo.desktop"),
                format!("[Desktop Entry]\nExec={program}\n"),
            )
            .unwrap();
        }
        let mut session = HashMap::from([
            ("HOME".to_string(), home.display().to_string()),
            ("XDG_DATA_DIRS".to_string(), shared.display().to_string()),
        ]);
        let found = |session: &_| find_entry("demo", &application_dirs(session));
        assert_eq!(found(&session).unwrap().command, ["own"]);

        session.insert("HOME".into(), "/nonexistent".into());
        assert_eq!(found(&session).unwrap().command, ["shared"]);
        session.insert("XDG_DATA_DIRS".into(), "/nonexistent".into());
        assert_eq!(found(&session).unwrap_err().code, "ApplicationNotFound");
    }

    #[test]
    fn a_name_may_itself_end_in_desktop() {
        let dir = TestDir::new("installed-app-names");
        for (file, program) in [
            ("org.chat.desktop.desktop", "chat"),
            ("org.calc.desktop", "calc"),
        ] {
            std::fs::write(dir.join(file), format!("[Desktop Entry]\nExec={program}\n")).unwrap();
        }
        let dirs = [dir.to_path_buf()];
        for (given, id) in [
            ("org.chat.desktop", "org.chat.desktop"),
            ("org.calc", "org.calc"),
            ("org.calc.desktop", "org.calc"),
        ] {
            let entry = find_entry(given, &dirs).unwrap();
            assert_eq!(entry.id, id, "{given}");
            for reported in [id.to_string(), format!("{id}.desktop")] {
                assert_eq!(
                    own_windows(&entry, vec![window(&reported, Some(1))]).len(),
                    1
                );
            }
        }
    }

    #[test]
    fn an_open_window_is_recognized_by_entry_name_or_window_class() {
        let entry = entry("[Desktop Entry]\nExec=demo\nStartupWMClass=Demo-Window\n").unwrap();
        let found =
            |windows| open_window(&entry, own_windows(&entry, windows), &[]).map(|(_, pid)| pid);
        for app_id in ["demo-app", "Demo-App.desktop", "demo-window"] {
            let windows = vec![window("other", Some(1)), window(app_id, Some(2))];
            assert_eq!(found(windows).unwrap(), 2, "{app_id}");
        }
        assert!(own_windows(&entry, vec![window("demo-app-beta", Some(3))]).is_empty());

        let mut hidden = window("demo-app", Some(4));
        hidden.hidden = true;
        assert_eq!(found(vec![hidden.clone()]).unwrap(), 4);
        assert_eq!(found(vec![window("demo-app", Some(5)), hidden]).unwrap(), 5);

        // A focused window of the same class is not preferred to the exact name.
        let mut focused = window("demo-window", Some(6));
        focused.focused = true;
        assert_eq!(
            found(vec![focused, window("demo-app", Some(7))]).unwrap(),
            7
        );

        assert_eq!(
            found(vec![window("demo-app", None)]).unwrap_err().code,
            "ApplicationAmbiguous"
        );
    }

    #[test]
    fn a_window_class_two_menu_entries_share_does_not_say_whose_window_it_is() {
        let dir = TestDir::new("installed-app-classes");
        let write = |file: &str, extra: &str| {
            let text = format!("[Desktop Entry]\nExec=demo\nStartupWMClass=Demo\n{extra}\n");
            std::fs::write(dir.join(file), text).unwrap();
        };
        let dirs = [dir.to_path_buf()];
        write("demo-one.desktop", "");
        write("demo-links.desktop", "NoDisplay=true");
        let found = |app_id: &str| {
            let entry = find_entry("demo-one", &dirs).unwrap();
            let windows = own_windows(&entry, vec![window(app_id, Some(1))]);
            open_window(&entry, windows, &dirs).map(|(_, pid)| pid)
        };
        assert_eq!(found("demo").unwrap(), 1);

        write("demo-two.desktop", "");
        let unclear = found("demo").unwrap_err();
        assert_eq!(unclear.code, "ApplicationAmbiguous");
        assert!(unclear.message.contains("demo-two"), "{unclear}");
        assert_eq!(found("demo-one").unwrap(), 1);
    }

    #[test]
    fn a_second_name_outside_the_menu_means_the_entry_in_it() {
        let dir = TestDir::new("installed-app-aliases");
        for (file, text) in [
            ("demo-browser", "Name=Demo\nIcon=demo\nExec=demo"),
            (
                "com.demo.Browser",
                "Name=Demo\nIcon=demo\nExec=demo-bin\nNoDisplay=true",
            ),
            (
                "demo-settings",
                "Name=Demo\nIcon=settings\nExec=settings\nNoDisplay=true",
            ),
            ("demo-links", "Name=Demo\nExec=demo\nNoDisplay=true"),
        ] {
            std::fs::write(
                dir.join(format!("{file}.desktop")),
                format!("[Desktop Entry]\n{text}\n"),
            )
            .unwrap();
        }
        let dirs = [dir.to_path_buf()];
        for (given, id) in [
            ("demo-browser", "demo-browser"),
            ("com.demo.Browser", "demo-browser"),
            ("demo-settings", "demo-settings"),
            ("demo-links", "demo-links"),
        ] {
            let entry = menu_entry(find_entry(given, &dirs).unwrap(), &dirs);
            assert_eq!(entry.id, id, "{given}");
        }
    }

    #[test]
    fn the_manager_gets_a_literal_command_and_the_session_it_lacks() {
        let entry = entry("[Desktop Entry]\nName=Demo\nPath=/srv\nExec=demo --flag\n").unwrap();
        let session = HashMap::from([("DISPLAY".to_string(), ":0".to_string())]);
        let env = Env::empty()
            .with("DISPLAY", ":9")
            .with("WAYLAND_DISPLAY", "wayland-1");
        let arguments = run_arguments(&entry, &session, &env);
        assert!(arguments.contains(&"--setenv=WAYLAND_DISPLAY=wayland-1".to_string()));
        assert!(!arguments.iter().any(|argument| argument.contains(":9")));
        assert!(arguments.contains(&"--working-directory=/srv".to_string()));
        assert!(
            arguments
                .iter()
                .any(|argument| argument.starts_with(r"--unit=app-skycua-demo\x2dapp@"))
        );
        assert!(arguments.ends_with(&["--".into(), "demo".into(), "--flag".into()]));
    }
}
