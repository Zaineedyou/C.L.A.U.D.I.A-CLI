//! Built-in file and command tools. Destructive tools require explicit approval in the TUI.

use std::{
    fs,
    io::Read,
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use serde_json::{json, Value};

use crate::files;

const READ_CAP: u64 = 2_000_000;
const MAX_OUT: usize = 60_000;
const COMMAND_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_LIST: usize = 300;
const MAX_HITS: usize = 100;
const MAX_VISITED: usize = 20_000;
const MAX_DEPTH: usize = 8;
const SKIP_DIRS: [&str; 2] = [".git", "node_modules"];

/// Instruksi OpenCode-style: beri model platform dan shell nyata agar sintaks command cocok.
pub fn tool_prompt() -> String {
    let shell = shell_spec();
    let syntax = match shell.kind {
        ShellKind::PowerShell => "Use PowerShell syntax (Get-ChildItem, Get-Content, Select-Object, $HOME); do not use Bash commands or redirections.",
        ShellKind::Cmd => "Use cmd.exe syntax (dir, type, findstr, %USERPROFILE%); do not use Bash or PowerShell syntax.",
        ShellKind::Bash => "Use Bash syntax (ls, grep, head, $HOME); quote paths containing spaces.",
        ShellKind::Zsh => "Use zsh/POSIX syntax; avoid Bash-only features and quote unmatched glob characters.",
        ShellKind::Fish => "Use fish syntax; do not assume Bash variable or redirection syntax.",
        ShellKind::Nu => "Use Nushell syntax; do not assume Bash or PowerShell syntax.",
        ShellKind::Posix => "Use POSIX sh syntax; do not assume Bash-only features.",
    };
    format!(
        "\n\nKamu dapat membaca file dan mengerjakan tugas coding lewat tools. Gunakan seperlunya hanya untuk permintaan user yang sedang dibahas. \
Perintah dijalankan pada {} menggunakan shell `{}`. {} \
Jika perlu pindah direktori, gunakan parameter workdir; hindari `cd` di dalam command. \
Eksekusi command, penulisan/pengubahan file, dan MCP tools meminta persetujuan user sebelum dijalankan. \
Jangan mengklaim aksi berhasil sebelum melihat hasil tool.",
        std::env::consts::OS,
        shell.program,
        syntax
    )
}

/// Seberapa bebas model boleh membaca file.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Access {
    /// Alat ditawarkan hanya kalau pesan user jelas meminta soal file.
    Auto,
    /// Alat selalu ditawarkan (model tetap diminta menunggu perintah user).
    Always,
    /// Alat tidak pernah ditawarkan.
    Never,
}

impl Access {
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_lowercase().as_str() {
            "auto" | "otomatis" => Some(Self::Auto),
            "on" | "selalu" | "always" => Some(Self::Always),
            "off" | "mati" | "never" => Some(Self::Never),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "otomatis (kalau diminta)",
            Self::Always => "selalu tersedia",
            Self::Never => "mati",
        }
    }
}

const ACTIONS: [&str; 22] = [
    "baca", "bacain", "lihat", "liat", "buka", "cek", "periksa", "cari", "temuin", "temukan", "tampilkan", "list",
    "show", "read", "open", "find", "search", "cat", "ls", "grep", "scan", "telusuri",
];
const OBJECTS: [&str; 18] = [
    "file", "folder", "direktori", "directory", "dir", "isi", "path", "storage", "sdcard", "repo", "kode", "code",
    "proyek", "project", "script", "log", "dokumen", "catatan",
];
const STRONG_OBJECTS: [&str; 5] = ["folder", "direktori", "directory", "sdcard", "storage"];

/// Apakah pesan ini jelas meminta sesuatu soal file/folder? Dipakai buat memutuskan menawarkan alat file.
pub fn asks_for_files(text: &str) -> bool {
    let lower = text.to_lowercase();
    let has_path = lower.split_whitespace().any(|w| {
        let w = w.trim_matches(|c: char| matches!(c, '"' | '\'' | '`' | ',' | '.' | '?' | '!' | ':' | ';' | '(' | ')'));
        (w.starts_with('@') && w.len() > 1)
            || (w.starts_with('/') && w.len() > 1)
            || w.starts_with("~/")
            || w.starts_with("./")
            || w.starts_with("../")
    });
    if has_path {
        return true;
    }
    let words: Vec<&str> = lower.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
    let has_action = words.iter().any(|w| ACTIONS.contains(w));
    let has_object = words.iter().any(|w| OBJECTS.contains(w));
    let has_strong = words.iter().any(|w| STRONG_OBJECTS.contains(w));
    (has_action && has_object) || has_strong
}

pub fn asks_for_tools(text: &str) -> bool {
    if asks_for_files(text) { return true; }
    let lower = text.to_lowercase();
    ["ubah", "edit", "buat", "bikin", "tambah", "tambahkan", "fitur", "tool", "tools", "mcp", "tulis", "implement", "implementasikan", "fix", "perbaiki", "refactor", "run", "jalankan", "execute", "command", "terminal", "shell", "build", "compile", "test", "uji", "install", "hapus", "delete", "commit", "push", "repo", "coding", "code"]
        .iter().any(|word| lower.split(|c: char| !c.is_alphanumeric()).any(|w| w == *word))
}

/// Definisi alat dalam format function-calling OpenAI.
pub fn definitions() -> Value {
    json!([
        {
            "type": "function",
            "function": {
                "name": "list_dir",
                "description": "Daftar isi sebuah folder di perangkat user (nama, tipe, ukuran). Hanya dipakai kalau user menyuruh.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "Path folder; mendukung ~ dan path relatif." },
                        "show_hidden": { "type": "boolean", "description": "Sertakan file tersembunyi (diawali titik)." }
                    },
                    "required": ["path"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "read_file",
                "description": "Baca file teks. Untuk file besar pakai start_line dan max_lines. Hanya dipakai kalau user menyuruh.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "Path file." },
                        "start_line": { "type": "integer", "description": "Mulai dari baris ke-n (default 1)." },
                        "max_lines": { "type": "integer", "description": "Jumlah baris maksimal (default 400)." }
                    },
                    "required": ["path"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "find_files",
                "description": "Cari file atau folder yang namanya mengandung teks tertentu di bawah sebuah folder (.git dan node_modules dilewati).",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "Folder awal pencarian." },
                        "name": { "type": "string", "description": "Teks yang harus ada di nama (tidak peka huruf besar/kecil)." }
                    },
                    "required": ["path", "name"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "grep",
                "description": "Cari teks di dalam file teks, di satu file atau di bawah sebuah folder (.git dan node_modules dilewati).",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "File atau folder yang dicari." },
                        "query": { "type": "string", "description": "Teks yang dicari (tidak peka huruf besar/kecil)." }
                    },
                    "required": ["path", "query"]
                }
            }
        },
        {"type":"function","function":{"name":"exec_command","description":"Run a command using the host shell named in the system instructions. Use workdir instead of cd. Requires user approval.","parameters":{"type":"object","properties":{"command":{"type":"string"},"workdir":{"type":"string","description":"Working directory for this command; defaults to the current directory."}},"required":["command"]}}},
        {"type":"function","function":{"name":"write_file","description":"Create or overwrite a UTF-8 text file. Requires user approval.","parameters":{"type":"object","properties":{"path":{"type":"string"},"content":{"type":"string"}},"required":["path","content"]}}},
        {"type":"function","function":{"name":"edit_file","description":"Replace one exact, unique text occurrence in a UTF-8 file. Requires user approval.","parameters":{"type":"object","properties":{"path":{"type":"string"},"old_text":{"type":"string"},"new_text":{"type":"string"}},"required":["path","old_text","new_text"]}}}
    ])
}

pub fn definitions_with_mcp(mcp: &[Value]) -> Value {
    let mut all = definitions().as_array().cloned().unwrap_or_default();
    all.extend_from_slice(mcp);
    Value::Array(all)
}

pub fn requires_approval(name: &str) -> bool {
    matches!(name, "exec_command" | "write_file" | "edit_file") || name.starts_with("mcp__")
}

/// Teks pendek buat ditampilkan ke user setiap kali model memakai alat.
pub fn label(name: &str, args: &Value) -> String {
    let path = args["path"].as_str().unwrap_or("?");
    match name {
        "list_dir" => format!("lihat folder {path}"),
        "read_file" => format!("baca {path}"),
        "find_files" => format!("cari nama '{}' di {path}", args["name"].as_str().unwrap_or("?")),
        "grep" => format!("cari teks '{}' di {path}", args["query"].as_str().unwrap_or("?")),
        "exec_command" => format!("jalankan command: {}", args["command"].as_str().unwrap_or("?")),
        "write_file" => format!("tulis file {path}"),
        "edit_file" => format!("edit file {path}"),
        name if name.starts_with("mcp__") => format!("MCP tool {name}"),
        other => other.to_string(),
    }
}

/// Jalankan alat. Kesalahan dikembalikan sebagai teks "Error: ..." supaya model bisa menyesuaikan diri.
pub fn run(name: &str, args: &Value) -> String {
    let result = match name {
        "list_dir" => list_dir(args),
        "read_file" => read_file(args),
        "find_files" => find_files(args),
        "grep" => grep(args),
        "exec_command" => exec_command(args),
        "write_file" => write_file(args),
        "edit_file" => edit_file(args),
        other => format!("Error: alat '{other}' nggak dikenal"),
    };
    cap(result)
}

fn cap(mut text: String) -> String {
    if text.len() > MAX_OUT {
        let cut = text.char_indices().map(|(i, _)| i).take_while(|&i| i <= MAX_OUT).last().unwrap_or(0);
        text.truncate(cut);
        text.push_str("\n... (dipotong)");
    }
    text
}

fn exec_command(args: &Value) -> String {
    let Some(command) = args["command"].as_str() else { return "Error: parameter command wajib".into() };
    let shell = shell_spec();
    let mut process = Command::new(&shell.program);
    process.args(shell_args(shell.kind, command));
    if let Some(workdir) = args["workdir"].as_str() {
        let path = files::expand(workdir);
        if !path.is_dir() {
            return format!("Error: workdir bukan folder yang tersedia: {}", path.display());
        }
        process.current_dir(path);
    }
    let child = process.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn();
    let mut child = match child {
        Ok(child) => child,
        Err(e) => return format!("Error menjalankan command dengan {}: {e}", shell.program),
    };
    let Some(stdout) = child.stdout.take() else { return "Error: stdout command tidak tersedia".into() };
    let Some(stderr) = child.stderr.take() else { return "Error: stderr command tidak tersedia".into() };
    let out_reader = thread::spawn(move || read_capped(stdout));
    let err_reader = thread::spawn(move || read_capped(stderr));
    let started = Instant::now();
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if started.elapsed() < COMMAND_TIMEOUT => thread::sleep(Duration::from_millis(50)),
            Ok(None) => {
                timed_out = true;
                let _ = child.kill();
                break child.wait().ok();
            }
            Err(_) => {
                let _ = child.kill();
                break child.wait().ok();
            }
        }
    };
    let (stdout, stdout_cut) = out_reader.join().unwrap_or_default();
    let (stderr, stderr_cut) = err_reader.join().unwrap_or_default();
    let mut text = String::from_utf8_lossy(&stdout).to_string();
    if !stderr.is_empty() { text.push_str("\n[stderr]\n"); text.push_str(&String::from_utf8_lossy(&stderr)); }
    if stdout_cut || stderr_cut { text.push_str("\n... (output dibatasi)"); }
    if timed_out { text.push_str("\n[command dihentikan: timeout 120 detik]"); }
    if let Some(status) = status {
        text.push_str(&format!("\n[exit status: {}]", status.code().map_or_else(|| "signal".into(), |c| c.to_string())));
    }
    text
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ShellKind {
    PowerShell,
    Cmd,
    Bash,
    Zsh,
    Fish,
    Nu,
    Posix,
}

#[derive(Clone, Debug)]
struct ShellSpec {
    program: String,
    kind: ShellKind,
}

fn shell_kind(program: &str) -> ShellKind {
    let name = Path::new(program)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or(program)
        .to_ascii_lowercase();
    match name.as_str() {
        "powershell" | "pwsh" => ShellKind::PowerShell,
        "cmd" => ShellKind::Cmd,
        "bash" => ShellKind::Bash,
        "zsh" => ShellKind::Zsh,
        "fish" => ShellKind::Fish,
        "nu" => ShellKind::Nu,
        _ => ShellKind::Posix,
    }
}

fn shell_args(kind: ShellKind, command: &str) -> Vec<String> {
    match kind {
        ShellKind::PowerShell => vec![
            "-NoLogo".into(),
            "-NoProfile".into(),
            "-NonInteractive".into(),
            "-Command".into(),
            command.into(),
        ],
        ShellKind::Cmd => vec!["/c".into(), command.into()],
        ShellKind::Zsh => vec!["+o".into(), "nomatch".into(), "-c".into(), command.into()],
        ShellKind::Bash | ShellKind::Posix => vec!["-c".into(), command.into()],
        ShellKind::Fish | ShellKind::Nu => vec!["-c".into(), command.into()],
    }
}

fn shell_spec() -> ShellSpec {
    if let Some(configured) = std::env::var("CLAUDIA_SHELL").ok().filter(|value| !value.trim().is_empty()) {
        return ShellSpec {
            kind: shell_kind(&configured),
            program: configured,
        };
    }

    #[cfg(windows)]
    {
        for candidate in ["pwsh.exe", "powershell.exe"] {
            if let Some(program) = find_on_path(candidate) {
                return ShellSpec {
                    kind: shell_kind(&program),
                    program,
                };
            }
        }
        if let Some(program) = find_git_bash().or_else(|| find_on_path("bash.exe")) {
            return ShellSpec {
                kind: ShellKind::Bash,
                program,
            };
        }
        let program = std::env::var("COMSPEC").unwrap_or_else(|_| "cmd.exe".into());
        return ShellSpec {
            kind: ShellKind::Cmd,
            program,
        };
    }

    #[cfg(not(windows))]
    {
        let program = std::env::var("SHELL")
            .ok()
            .filter(|value| !value.trim().is_empty() && compatible_shell(value))
            .or_else(|| find_on_path("bash"))
            .unwrap_or_else(|| "/bin/sh".into());
        ShellSpec {
            kind: shell_kind(&program),
            program,
        }
    }
}

fn find_on_path(executable: &str) -> Option<String> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|directory| directory.join(executable))
        .find(|candidate| candidate.is_file())
        .map(|candidate| candidate.to_string_lossy().into_owned())
}

#[cfg(windows)]
fn find_git_bash() -> Option<String> {
    let git = find_on_path("git.exe")?;
    let git_bin = Path::new(&git).parent()?;
    let bash = git_bin.parent()?.join("bin").join("bash.exe");
    bash.is_file().then(|| bash.to_string_lossy().into_owned())
}

fn compatible_shell(program: &str) -> bool {
    !matches!(shell_name(program).as_str(), "fish" | "nu")
}

fn shell_name(program: &str) -> String {
    Path::new(program)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or(program)
        .to_ascii_lowercase()
}

fn read_capped(mut reader: impl Read) -> (Vec<u8>, bool) {
    let mut output = Vec::with_capacity(MAX_OUT);
    let mut buffer = [0u8; 4096];
    let mut truncated = false;
    loop {
        match reader.read(&mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(count) => {
                let remaining = MAX_OUT.saturating_sub(output.len());
                output.extend_from_slice(&buffer[..count.min(remaining)]);
                truncated |= count > remaining;
            }
        }
    }
    (output, truncated)
}

fn write_file(args: &Value) -> String {
    let (Some(raw), Some(content)) = (args["path"].as_str(), args["content"].as_str()) else { return "Error: parameter path dan content wajib".into() };
    if content.len() > 2_000_000 { return "Error: file melebihi batas 2 MB".into(); }
    let path = files::expand(raw);
    if let Some(parent) = path.parent() { if let Err(e) = fs::create_dir_all(parent) { return format!("Error membuat folder: {e}"); } }
    match fs::write(&path, content) { Ok(()) => format!("Berhasil menulis {} ({} byte)", path.display(), content.len()), Err(e) => format!("Error menulis {}: {e}", path.display()) }
}

fn edit_file(args: &Value) -> String {
    let (Some(raw), Some(old), Some(new)) = (args["path"].as_str(), args["old_text"].as_str(), args["new_text"].as_str()) else { return "Error: path, old_text, dan new_text wajib".into() };
    if old.is_empty() { return "Error: old_text tidak boleh kosong".into(); }
    let path = files::expand(raw);
    let text = match fs::read_to_string(&path) { Ok(s) => s, Err(e) => return format!("Error membaca {}: {e}", path.display()) };
    let mut matches = text.match_indices(old);
    let Some((at, _)) = matches.next() else { return "Error: old_text tidak ditemukan; file tidak diubah".into() };
    if matches.next().is_some() { return "Error: old_text muncul lebih dari sekali; file tidak diubah".into(); }
    let mut updated = text;
    updated.replace_range(at..at + old.len(), new);
    match fs::write(&path, updated) { Ok(()) => format!("Berhasil mengedit {}", path.display()), Err(e) => format!("Error menulis {}: {e}", path.display()) }
}

fn list_dir(args: &Value) -> String {
    let Some(raw) = args["path"].as_str() else { return "Error: parameter path wajib".to_string() };
    let path = files::expand(raw);
    let hidden = args["show_hidden"].as_bool().unwrap_or(false);
    let read = match fs::read_dir(&path) {
        Ok(read) => read,
        Err(e) => return format!("Error: {}: {e}", path.display()),
    };
    let mut rows: Vec<(bool, String, u64)> = read
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            if !hidden && name.starts_with('.') {
                return None;
            }
            let meta = fs::metadata(e.path()).ok();
            let is_dir = meta.as_ref().map(|m| m.is_dir()).unwrap_or(false);
            Some((is_dir, name, meta.map(|m| m.len()).unwrap_or(0)))
        })
        .collect();
    rows.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.to_lowercase().cmp(&b.1.to_lowercase())));
    let total = rows.len();
    let mut out = format!("{} ({total} item):\n", path.display());
    for (is_dir, name, size) in rows.iter().take(MAX_LIST) {
        if *is_dir {
            out.push_str(&format!("{name}/\n"));
        } else {
            out.push_str(&format!("{name}  ({})\n", files::human_size(*size)));
        }
    }
    if total > MAX_LIST {
        out.push_str(&format!("... ({} lainnya)\n", total - MAX_LIST));
    }
    out
}

fn read_file(args: &Value) -> String {
    let Some(raw) = args["path"].as_str() else { return "Error: parameter path wajib".to_string() };
    let path = files::expand(raw);
    let meta = match fs::metadata(&path) {
        Ok(meta) => meta,
        Err(e) => return format!("Error: {}: {e}", path.display()),
    };
    if meta.is_dir() {
        return format!("Error: {} adalah folder, pakai list_dir", path.display());
    }
    let mut bytes = Vec::new();
    if let Err(e) = fs::File::open(&path).and_then(|file| file.take(READ_CAP).read_to_end(&mut bytes)) {
        return format!("Error: {}: {e}", path.display());
    }
    if bytes[..bytes.len().min(8000)].contains(&0) {
        return format!("Error: {} bukan file teks (biner)", path.display());
    }
    let text = String::from_utf8_lossy(&bytes);
    let total = text.lines().count();
    let start = args["start_line"].as_u64().unwrap_or(1).max(1) as usize;
    let max_lines = args["max_lines"].as_u64().unwrap_or(400).clamp(1, 2000) as usize;

    let mut body = String::new();
    let mut last = start.saturating_sub(1);
    for (i, line) in text.lines().enumerate().skip(start - 1).take(max_lines) {
        if body.len() + line.len() > MAX_OUT {
            break;
        }
        body.push_str(&format!("{}: {line}\n", i + 1));
        last = i + 1;
    }
    let mut out = format!("{} ({}, {total} baris, tampil {start}-{last}):\n{body}", path.display(), files::human_size(meta.len()));
    if last < total {
        out.push_str(&format!("... (masih ada; lanjut dengan start_line={})\n", last + 1));
    }
    if meta.len() > READ_CAP {
        out.push_str("(file lebih besar dari 2 MB, hanya bagian awal yang dibaca)\n");
    }
    out
}

/// Jelajah folder tanpa mengikuti symlink; `visit` mengembalikan false untuk berhenti.
fn walk(root: &Path, visit: &mut dyn FnMut(&Path, bool) -> bool) {
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        let Ok(read) = fs::read_dir(&dir) else { continue };
        let mut entries: Vec<fs::DirEntry> = read.filter_map(|e| e.ok()).collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let Ok(kind) = entry.file_type() else { continue };
            let path = entry.path();
            let is_dir = kind.is_dir();
            if !visit(&path, is_dir) {
                return;
            }
            let name = entry.file_name().to_string_lossy().to_string();
            let skip = SKIP_DIRS.contains(&name.as_str());
            if is_dir && depth < MAX_DEPTH && !skip {
                stack.push((path, depth + 1));
            }
        }
    }
}

fn find_files(args: &Value) -> String {
    let (Some(raw), Some(query)) = (args["path"].as_str(), args["name"].as_str()) else {
        return "Error: parameter path dan name wajib".to_string();
    };
    let root = files::expand(raw);
    let needle = query.to_lowercase();
    let mut hits: Vec<String> = Vec::new();
    let mut visited = 0;
    walk(&root, &mut |path, is_dir| {
        visited += 1;
        let name = path.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
        if name.contains(&needle) {
            hits.push(format!("{}{}", path.display(), if is_dir { "/" } else { "" }));
        }
        hits.len() < MAX_HITS && visited < MAX_VISITED
    });
    if hits.is_empty() {
        format!("Tidak ada nama yang mengandung '{query}' di {}", root.display())
    } else {
        hits.join("\n")
    }
}

fn grep_file(path: &Path, needle: &str, hits: &mut Vec<String>) {
    let Ok(meta) = fs::metadata(path) else { return };
    if meta.len() > 1_000_000 {
        return;
    }
    let Ok(bytes) = fs::read(path) else { return };
    if bytes[..bytes.len().min(4000)].contains(&0) {
        return;
    }
    let text = String::from_utf8_lossy(&bytes);
    for (i, line) in text.lines().enumerate() {
        if line.to_lowercase().contains(needle) {
            let shown: String = line.trim().chars().take(200).collect();
            hits.push(format!("{}:{}: {shown}", path.display(), i + 1));
            if hits.len() >= MAX_HITS {
                return;
            }
        }
    }
}

fn grep(args: &Value) -> String {
    let (Some(raw), Some(query)) = (args["path"].as_str(), args["query"].as_str()) else {
        return "Error: parameter path dan query wajib".to_string();
    };
    let root = files::expand(raw);
    let needle = query.to_lowercase();
    let mut hits: Vec<String> = Vec::new();
    match fs::metadata(&root) {
        Ok(meta) if meta.is_file() => grep_file(&root, &needle, &mut hits),
        Ok(_) => {
            let mut scanned = 0;
            walk(&root, &mut |path, is_dir| {
                if !is_dir {
                    scanned += 1;
                    grep_file(path, &needle, &mut hits);
                }
                scanned < 5000 && hits.len() < MAX_HITS
            });
        }
        Err(e) => return format!("Error: {}: {e}", root.display()),
    }
    if hits.is_empty() {
        format!("Tidak ketemu '{query}' di {}", root.display())
    } else {
        hits.join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_explicit_file_requests_enable_tools() {
        assert!(asks_for_files("tolong baca file ~/catatan.txt"));
        assert!(asks_for_files("lihat isi folder download"));
        assert!(asks_for_files("jelasin /sdcard/Download/a.txt"));
        assert!(!asks_for_files("halo apa kabar"));
        assert!(!asks_for_files("jelasin cara kerja rust ownership"));
    }

    #[test]
    fn access_modes_parse() {
        assert!(Access::parse("ON") == Some(Access::Always));
        assert!(Access::parse("mati") == Some(Access::Never));
        assert!(Access::parse("entah").is_none());
    }

    #[test]
    fn coding_requests_enable_tools_but_smalltalk_does_not() {
        assert!(asks_for_tools("tambahkan fitur MCP dan tools execution"));
        assert!(asks_for_tools("jalankan cargo test di repo ini"));
        assert!(!asks_for_tools("halo apa kabar"));
    }

    #[test]
    fn mutation_and_mcp_tools_require_approval() {
        assert!(requires_approval("exec_command"));
        assert!(requires_approval("write_file"));
        assert!(requires_approval("mcp__github__create_issue"));
        assert!(!requires_approval("read_file"));
    }

    #[cfg(unix)]
    #[test]
    fn shell_tool_captures_output_and_exit_code() {
        let output = run(
            "exec_command",
            &json!({ "command": "printf stdout; printf stderr >&2; exit 7" }),
        );
        assert!(output.contains("stdout"));
        assert!(output.contains("[stderr]\nstderr"), "{output:?}");
        assert!(output.contains("[exit status: 7]"), "{output:?}");
    }

    #[test]
    fn shell_arguments_follow_opencode_shell_rules() {
        assert_eq!(
            shell_args(ShellKind::PowerShell, "Get-ChildItem"),
            ["-NoLogo", "-NoProfile", "-NonInteractive", "-Command", "Get-ChildItem"]
        );
        assert_eq!(shell_args(ShellKind::Cmd, "dir"), ["/c", "dir"]);
        assert_eq!(shell_args(ShellKind::Bash, "ls"), ["-c", "ls"]);
        assert_eq!(shell_args(ShellKind::Zsh, "echo *"), ["+o", "nomatch", "-c", "echo *"]);
    }

    #[test]
    fn incompatible_shells_are_not_selected_implicitly() {
        assert!(!compatible_shell("/usr/bin/fish"));
        assert!(!compatible_shell("/usr/bin/nu"));
        assert!(compatible_shell("/bin/bash"));
        assert_eq!(shell_kind("pwsh"), ShellKind::PowerShell);
        assert_eq!(shell_kind("cmd.exe"), ShellKind::Cmd);
    }

    #[cfg(unix)]
    #[test]
    fn shell_tool_honors_working_directory() {
        let output = run(
            "exec_command",
            &json!({ "command": "pwd", "workdir": "/tmp" }),
        );
        assert!(output.contains("/tmp"), "{output:?}");
    }
}
