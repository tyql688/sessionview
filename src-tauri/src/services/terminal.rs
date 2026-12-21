use std::process::Command;

use anyhow::Context;

pub(crate) fn launch_terminal(
    target: &str,
    command: &str,
    cwd: Option<&str>,
) -> anyhow::Result<()> {
    if command.trim().is_empty() {
        anyhow::bail!("Command is empty");
    }

    #[cfg(target_os = "macos")]
    {
        match target {
            "terminal" => launch_macos_terminal(command, cwd),
            "iterm2" => launch_iterm(command, cwd),
            "ghostty" => launch_ghostty(command, cwd),
            "kitty" => launch_kitty(command, cwd),
            "warp" => launch_warp(command, cwd),
            "wezterm" => launch_wezterm(command, cwd),
            "alacritty" => launch_alacritty(command, cwd),
            _ => launch_macos_terminal(command, cwd),
        }
    }

    #[cfg(target_os = "windows")]
    {
        launch_windows_terminal(target, command, cwd)
    }

    #[cfg(target_os = "linux")]
    {
        match target {
            "gnome-terminal" => launch_linux_gnome_terminal(command, cwd),
            "konsole" => launch_linux_konsole(command, cwd),
            "xterm" => launch_linux_xterm(command, cwd),
            "alacritty" => launch_linux_alacritty(command, cwd),
            "kitty" => launch_linux_kitty(command, cwd),
            "wezterm" => launch_linux_wezterm(command, cwd),
            _ => launch_linux_default(command, cwd),
        }
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        anyhow::bail!("Terminal launch is not supported on this platform")
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn open_qoder(id: &str) -> anyhow::Result<bool> {
    if !std::path::Path::new("/Applications/Qoder.app").is_dir()
        && !dirs::home_dir().is_some_and(|home| home.join("Applications/Qoder.app").is_dir())
    {
        return Ok(false);
    }
    let url = format!("qoder://chat/open?sessionId={id}");
    let status = Command::new("/usr/bin/open")
        .args(["-b", "com.qoder.app", &url])
        .status()
        .context("Failed to open Qoder for macOS")?;
    if !status.success() {
        anyhow::bail!("Qoder could not open the requested session");
    }
    Ok(true)
}

#[cfg(all(windows, feature = "gui"))]
pub(crate) fn open_qoder(id: &str) -> anyhow::Result<bool> {
    const ERROR_NO_ASSOCIATION: i32 = 1155;
    let url = format!("qoder://chat/open?sessionId={id}");
    match tauri_plugin_opener::open_url(url, None::<&str>) {
        Ok(()) => Ok(true),
        Err(tauri_plugin_opener::Error::Io(error))
            if error.raw_os_error() == Some(ERROR_NO_ASSOCIATION) =>
        {
            Ok(false)
        }
        Err(error) => Err(error).context("Failed to open Qoder for Windows"),
    }
}

#[cfg(target_os = "macos")]
fn launch_macos_terminal(command: &str, cwd: Option<&str>) -> anyhow::Result<()> {
    let full_command = build_shell_command(command, cwd);
    let escaped = escape_osascript(&full_command);
    // Use "do script" without "in window" to always create a new tab
    // in the frontmost window (or a new window if none exists).
    // Activate first to avoid racing with Terminal's own startup window.
    let script = format!(
        r#"tell application "Terminal"
    activate
    do script "{escaped}"
end tell"#
    );

    let status = Command::new("osascript")
        .arg("-e")
        .arg(script)
        .status()
        .context("Failed to launch Terminal")?;

    if status.success() {
        Ok(())
    } else {
        anyhow::bail!("Terminal command execution failed")
    }
}

#[cfg(target_os = "macos")]
fn launch_iterm(command: &str, cwd: Option<&str>) -> anyhow::Result<()> {
    let full_command = build_shell_command(command, cwd);
    let escaped = escape_osascript(&full_command);
    let script = format!(
        r#"tell application "iTerm"
    activate
    if (count of windows) > 0 then
        tell current window
            create tab with default profile
            tell current session
                write text "{escaped}"
            end tell
        end tell
    else
        create window with default profile
        tell current session of current window
            write text "{escaped}"
        end tell
    end if
end tell"#
    );

    let status = Command::new("osascript")
        .arg("-e")
        .arg(script)
        .status()
        .context("Failed to launch iTerm")?;

    if status.success() {
        Ok(())
    } else {
        anyhow::bail!("iTerm command execution failed")
    }
}

#[cfg(target_os = "macos")]
fn launch_ghostty(command: &str, cwd: Option<&str>) -> anyhow::Result<()> {
    let args = build_ghostty_args(command, cwd);

    let status = Command::new("open")
        .args(args.iter().map(String::as_str))
        .status()
        .context("Failed to launch Ghostty")?;

    if status.success() {
        Ok(())
    } else {
        anyhow::bail!("Failed to launch Ghostty. Make sure it is installed.")
    }
}

#[cfg(target_os = "macos")]
fn build_ghostty_args(command: &str, cwd: Option<&str>) -> Vec<String> {
    let input = ghostty_raw_input(command);

    let mut args = vec![
        "-na".to_string(),
        "Ghostty".to_string(),
        "--args".to_string(),
        "--quit-after-last-window-closed=true".to_string(),
    ];

    if let Some(dir) = cwd
        && !dir.trim().is_empty()
    {
        args.push(format!("--working-directory={dir}"));
    }

    args.push(format!("--input={input}"));
    args
}

#[cfg(target_os = "macos")]
fn ghostty_raw_input(command: &str) -> String {
    let mut escaped = String::from("raw:");
    for ch in command.chars() {
        match ch {
            '\\' => escaped.push_str("\\\\"),
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            _ => escaped.push(ch),
        }
    }
    escaped.push_str("\\n");
    escaped
}

#[cfg(target_os = "macos")]
fn launch_warp(command: &str, cwd: Option<&str>) -> anyhow::Result<()> {
    let full_command = build_shell_command(command, cwd);
    let escaped = escape_osascript(&full_command);
    let script = format!(
        r#"tell application "Warp"
    activate
    delay 0.5
    tell application "System Events"
        keystroke "{escaped}"
        key code 36
    end tell
end tell"#
    );

    let status = Command::new("osascript")
        .arg("-e")
        .arg(script)
        .status()
        .context("Failed to launch Warp")?;

    if status.success() {
        Ok(())
    } else {
        anyhow::bail!("Failed to launch Warp. Make sure it is installed.")
    }
}

#[cfg(target_os = "macos")]
fn launch_kitty(command: &str, cwd: Option<&str>) -> anyhow::Result<()> {
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".to_string());

    let mut cmd = Command::new("open");
    cmd.arg("-na").arg("kitty").arg("--args");

    if let Some(dir) = cwd
        && !dir.trim().is_empty()
    {
        cmd.arg("--directory").arg(dir);
    }

    cmd.arg("-e").arg(&shell).arg("-c").arg(command);

    let status = cmd.status().context("Failed to launch Kitty")?;

    if status.success() {
        Ok(())
    } else {
        anyhow::bail!("Failed to launch Kitty. Make sure it is installed.")
    }
}

#[cfg(target_os = "macos")]
fn launch_wezterm(command: &str, cwd: Option<&str>) -> anyhow::Result<()> {
    let full_command = build_shell_command(command, None);
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".to_string());

    let mut args = vec!["-na", "WezTerm", "--args", "start"];

    if let Some(dir) = cwd {
        args.push("--cwd");
        args.push(dir);
    }

    args.push("--");
    args.push(&shell);
    args.push("-c");
    args.push(&full_command);

    let status = Command::new("open")
        .args(&args)
        .status()
        .context("Failed to launch WezTerm")?;

    if status.success() {
        Ok(())
    } else {
        anyhow::bail!("Failed to launch WezTerm.")
    }
}

#[cfg(target_os = "macos")]
fn launch_alacritty(command: &str, cwd: Option<&str>) -> anyhow::Result<()> {
    let full_command = build_shell_command(command, None);
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".to_string());

    let mut args = vec!["-na", "Alacritty", "--args"];

    if let Some(dir) = cwd {
        args.push("--working-directory");
        args.push(dir);
    }

    args.push("-e");
    args.push(&shell);
    args.push("-c");
    args.push(&full_command);

    let status = Command::new("open")
        .args(&args)
        .status()
        .context("Failed to launch Alacritty")?;

    if status.success() {
        Ok(())
    } else {
        anyhow::bail!("Failed to launch Alacritty.")
    }
}

#[cfg(target_os = "macos")]
fn build_shell_command(command: &str, cwd: Option<&str>) -> String {
    match cwd {
        Some(dir) if !dir.trim().is_empty() => {
            format!("cd {} && {}", shell_escape(dir), command)
        }
        _ => command.to_string(),
    }
}

#[cfg(not(windows))]
pub(crate) fn shell_escape(value: &str) -> String {
    // Single-quote wrapping is the POSIX-safe approach: only ' needs escaping
    let escaped = value.replace('\'', "'\\''");
    format!("'{escaped}'")
}

#[cfg(target_os = "macos")]
fn escape_osascript(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\r', "")
}

/// Pass the project directory through the process API so shell expansion,
/// wildcard characters and the console code page cannot alter it.
#[cfg(any(windows, test))]
fn windows_terminal_process(target: &str, cwd: Option<&str>) -> Command {
    let mut process = match target {
        "powershell" => {
            let mut shell = Command::new("powershell.exe");
            shell.args(["-NoExit", "-Command"]);
            shell
        }
        "cmd" => {
            let mut shell = Command::new("cmd.exe");
            shell.args(["/D", "/K"]);
            shell
        }
        _ => {
            let mut terminal = Command::new("wt.exe");
            if let Some(dir) = cwd {
                terminal.args(["-d", dir]);
            }
            terminal.args(["cmd.exe", "/D", "/K"]);
            return terminal;
        }
    };
    if let Some(dir) = cwd {
        process.current_dir(dir);
    }
    process
}

#[cfg(windows)]
fn launch_windows_terminal(target: &str, command: &str, cwd: Option<&str>) -> anyhow::Result<()> {
    use std::os::windows::process::CommandExt;

    const CREATE_NEW_CONSOLE: u32 = 0x00000010;
    let mut process = windows_terminal_process(target, cwd);
    if matches!(target, "powershell" | "cmd") {
        process.creation_flags(CREATE_NEW_CONSOLE);
    }
    if target == "powershell" {
        process.arg(command);
    } else {
        // /K takes the validated resume command as shell syntax. Preserve
        // the quotes around the Qoder profile path exactly once.
        process.raw_arg(command);
    }
    process
        .spawn()
        .with_context(|| format!("failed to launch {target}"))?;
    Ok(())
}

// --- Linux terminal launchers ---

#[cfg(target_os = "linux")]
fn linux_shell_command(command: &str, cwd: Option<&str>) -> String {
    match cwd {
        Some(dir) if !dir.trim().is_empty() => {
            let escaped = dir.replace('\'', "'\\''");
            format!("cd '{}' && {}", escaped, command)
        }
        _ => command.to_string(),
    }
}

#[cfg(target_os = "linux")]
fn launch_linux_generic(
    terminal: &str,
    args_builder: impl FnOnce(&str, &str) -> Vec<String>,
    command: &str,
    cwd: Option<&str>,
) -> anyhow::Result<()> {
    let full = linux_shell_command(command, cwd);
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/bash".to_string());
    let args = args_builder(&shell, &full);
    Command::new(terminal)
        .args(&args)
        .spawn()
        .with_context(|| format!("failed to launch {terminal}"))?;
    Ok(())
}

#[cfg(target_os = "linux")]
fn launch_linux_gnome_terminal(command: &str, cwd: Option<&str>) -> anyhow::Result<()> {
    launch_linux_generic(
        "gnome-terminal",
        |shell, full| vec!["--".into(), shell.into(), "-c".into(), full.into()],
        command,
        cwd,
    )
}

#[cfg(target_os = "linux")]
fn launch_linux_konsole(command: &str, cwd: Option<&str>) -> anyhow::Result<()> {
    launch_linux_generic(
        "konsole",
        |shell, full| vec!["-e".into(), shell.into(), "-c".into(), full.into()],
        command,
        cwd,
    )
}

#[cfg(target_os = "linux")]
fn launch_linux_xterm(command: &str, cwd: Option<&str>) -> anyhow::Result<()> {
    launch_linux_generic(
        "xterm",
        |shell, full| vec!["-e".into(), shell.into(), "-c".into(), full.into()],
        command,
        cwd,
    )
}

#[cfg(target_os = "linux")]
fn launch_linux_alacritty(command: &str, cwd: Option<&str>) -> anyhow::Result<()> {
    let full = linux_shell_command(command, None);
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/bash".to_string());
    let mut cmd = Command::new("alacritty");
    if let Some(dir) = cwd
        && !dir.trim().is_empty()
    {
        cmd.arg("--working-directory").arg(dir);
    }
    cmd.args(["-e", &shell, "-c", &full]);
    cmd.spawn().context("failed to launch alacritty")?;
    Ok(())
}

#[cfg(target_os = "linux")]
fn launch_linux_kitty(command: &str, cwd: Option<&str>) -> anyhow::Result<()> {
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/bash".to_string());
    let mut cmd = Command::new("kitty");
    if let Some(dir) = cwd
        && !dir.trim().is_empty()
    {
        cmd.arg("--directory").arg(dir);
    }
    cmd.args(["-e", &shell, "-c", command]);
    cmd.spawn().context("failed to launch kitty")?;
    Ok(())
}

#[cfg(target_os = "linux")]
fn launch_linux_wezterm(command: &str, cwd: Option<&str>) -> anyhow::Result<()> {
    let full = linux_shell_command(command, None);
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/bash".to_string());
    let mut cmd = Command::new("wezterm");
    cmd.arg("start");
    if let Some(dir) = cwd
        && !dir.trim().is_empty()
    {
        cmd.arg("--cwd").arg(dir);
    }
    cmd.args(["--", &shell, "-c", &full]);
    cmd.spawn().context("failed to launch wezterm")?;
    Ok(())
}

#[cfg(target_os = "linux")]
fn launch_linux_default(command: &str, cwd: Option<&str>) -> anyhow::Result<()> {
    // Try common terminals in order of popularity
    let terminals = ["gnome-terminal", "konsole", "xfce4-terminal", "xterm"];

    for term in &terminals {
        let result = launch_linux_generic(
            term,
            |shell, full| vec!["--".into(), shell.into(), "-c".into(), full.into()],
            command,
            cwd,
        );
        if result.is_ok() {
            return Ok(());
        }
    }

    anyhow::bail!("no supported terminal emulator found; install gnome-terminal, konsole, or xterm")
}

#[cfg(test)]
mod tests {
    use super::windows_terminal_process;
    use std::path::Path;

    #[test]
    fn windows_resume_preserves_the_literal_working_directory() {
        let dir = r"C:\Users\示例 用户\[work] & demo";
        for target in ["cmd", "powershell"] {
            let process = windows_terminal_process(target, Some(dir));
            assert_eq!(process.get_current_dir(), Some(Path::new(dir)));
            assert!(
                !process
                    .get_args()
                    .any(|arg| arg.to_string_lossy().contains(dir))
            );
        }
        let terminal = windows_terminal_process("windows-terminal", Some(dir));
        assert_eq!(
            terminal.get_args().collect::<Vec<_>>(),
            ["-d", dir, "cmd.exe", "/D", "/K"]
        );
    }
}
