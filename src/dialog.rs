// ------------------------- SYSTEM DIALOGS -------------------------
// tkinter-like dialogs: PowerShell / osascript / zenity.

use std::process::{Command, Stdio};

use crate::paths::normpath;
use crate::ui::{paint, RED};

#[cfg(windows)]
mod dlg {
    use std::process::Command;

    fn q(s: &str) -> String {
        format!("'{}'", s.replace('\'', "''"))
    }
    fn ps(script: String) -> Command {
        let mut c = Command::new("powershell");
        c.args(["-NoProfile", "-STA", "-Command"]).arg(script);
        c
    }
    const HEAD: &str = "Add-Type -AssemblyName System.Windows.Forms; \
        [Console]::OutputEncoding=[System.Text.Encoding]::UTF8; \
        $o=New-Object System.Windows.Forms.Form; $o.TopMost=$true; ";

    pub fn folder(initial: &str, title: &str) -> Command {
        ps(format!(
            "{HEAD}$d=New-Object System.Windows.Forms.FolderBrowserDialog; \
             $d.Description={}; $d.SelectedPath={}; \
             if($d.ShowDialog($o) -eq [System.Windows.Forms.DialogResult]::OK){{Write-Output $d.SelectedPath}}",
            q(title),
            q(initial)
        ))
    }
    pub fn open_txt() -> Command {
        ps(format!(
            "{HEAD}$d=New-Object System.Windows.Forms.OpenFileDialog; \
             $d.Title={}; $d.Filter={}; \
             if($d.ShowDialog($o) -eq [System.Windows.Forms.DialogResult]::OK){{Write-Output $d.FileName}}",
            q("Links file"),
            q("Text|*.txt;*.list;*.csv|All files|*.*")
        ))
    }
    pub fn save(dir: &str, ext: &str, name: &str) -> Command {
        let e = ext.trim_start_matches('.');
        ps(format!(
            "{HEAD}$d=New-Object System.Windows.Forms.SaveFileDialog; \
             $d.Title={}; $d.InitialDirectory={}; $d.FileName={}; $d.DefaultExt={}; \
             $d.Filter={}; $d.OverwritePrompt=$false; \
             if($d.ShowDialog($o) -eq [System.Windows.Forms.DialogResult]::OK){{Write-Output $d.FileName}}",
            q("Save as - folder and name"),
            q(dir),
            q(name),
            q(e),
            q(&format!("Audio|*{ext}|All files|*.*"))
        ))
    }
    pub fn clipboards() -> Vec<Command> {
        vec![ps(
            "[Console]::OutputEncoding=[System.Text.Encoding]::UTF8; Get-Clipboard -Raw".to_string(),
        )]
    }
}

#[cfg(target_os = "macos")]
mod dlg {
    use std::process::Command;

    fn esc(s: &str) -> String {
        s.replace('\\', "\\\\").replace('"', "\\\"")
    }
    fn osa(script: String) -> Command {
        let mut c = Command::new("osascript");
        c.arg("-e").arg(script);
        c
    }
    pub fn folder(initial: &str, title: &str) -> Command {
        osa(format!(
            "POSIX path of (choose folder with prompt \"{}\" default location POSIX file \"{}\")",
            esc(title),
            esc(initial)
        ))
    }
    pub fn open_txt() -> Command {
        osa("POSIX path of (choose file with prompt \"Links file\")".to_string())
    }
    pub fn save(dir: &str, ext: &str, name: &str) -> Command {
        osa(format!(
            "POSIX path of (choose file name with prompt \"Save as - folder and name\" \
             default name \"{}{}\" default location POSIX file \"{}\")",
            esc(name),
            esc(ext),
            esc(dir)
        ))
    }
    pub fn clipboards() -> Vec<Command> {
        vec![Command::new("pbpaste")]
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
mod dlg {
    use std::process::Command;

    pub fn folder(initial: &str, title: &str) -> Command {
        let mut c = Command::new("zenity");
        c.args(["--file-selection", "--directory"])
            .arg(format!("--title={title}"))
            .arg(format!("--filename={}/", initial.trim_end_matches('/')));
        c
    }
    pub fn open_txt() -> Command {
        let mut c = Command::new("zenity");
        c.args(["--file-selection", "--title=Links file"])
            .arg("--file-filter=Text | *.txt *.list *.csv")
            .arg("--file-filter=All files | *");
        c
    }
    pub fn save(dir: &str, ext: &str, name: &str) -> Command {
        let mut c = Command::new("zenity");
        c.args(["--file-selection", "--save", "--title=Save as - folder and name"])
            .arg(format!("--filename={}/{}{}", dir.trim_end_matches('/'), name, ext));
        c
    }
    pub fn clipboards() -> Vec<Command> {
        let mut a = Command::new("wl-paste");
        a.arg("-n");
        let mut b = Command::new("xclip");
        b.args(["-selection", "clipboard", "-o"]);
        let mut c = Command::new("xsel");
        c.arg("-ob");
        vec![a, b, c]
    }
}

fn run_ui(cmd: &mut Command) -> Result<Option<String>, ()> {
    let out = cmd.stdin(Stdio::null()).stderr(Stdio::null()).output().map_err(|_| ())?;
    let s = String::from_utf8_lossy(&out.stdout);
    let s = s.trim_start_matches('\u{feff}').trim().to_string();
    Ok(if s.is_empty() { None } else { Some(s) })
}

fn ui_result(r: Result<Option<String>, ()>) -> Option<String> {
    match r {
        Ok(v) => v,
        Err(_) => {
            println!("{}", paint(RED, "  [x] File dialog unavailable, enter manually."));
            None
        }
    }
}

pub fn pick_folder(initial: &str, title: &str) -> Option<String> {
    ui_result(run_ui(&mut dlg::folder(initial, title))).map(|p| normpath(&p))
}

pub fn pick_txt() -> Option<String> {
    ui_result(run_ui(&mut dlg::open_txt())).map(|p| normpath(&p))
}

/// "Save as" dialog - folder and file name at once.
pub fn pick_save(initial_dir: &str, ext: &str, initial_name: &str) -> Option<String> {
    ui_result(run_ui(&mut dlg::save(initial_dir, ext, initial_name))).map(|p| normpath(&p))
}

pub fn clipboard_text() -> String {
    for mut c in dlg::clipboards() {
        if let Ok(o) = c.stdin(Stdio::null()).stderr(Stdio::null()).output() {
            if o.status.success() {
                return String::from_utf8_lossy(&o.stdout).trim_start_matches('\u{feff}').to_string();
            }
        }
    }
    println!("{}", paint(RED, "  [x] Clipboard unavailable, enter manually."));
    String::new()
}
