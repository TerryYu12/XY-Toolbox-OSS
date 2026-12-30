//! Where each agent keeps its files on this computer. Every reader goes through here, so a folder the user
//! moved is found the same way by usage, quota and account pages. `agent_homes.py` follows the same rules.
//!
//! Order: the agent's own environment variable, its default folder, then further homes beside those two
//! (one per account, as in `~/.codex-work`). The search for further homes follows yetone/magpie `internal/appdir`.
//! Variables belong to the signed-in user: they are ignored when `user` is another folder (tests, copies).
use std::env;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

fn same(a: &Path, b: &Path) -> bool {
    let key = |p: &Path| fs::canonicalize(p).unwrap_or_else(|_| p.into()).to_string_lossy().trim_end_matches(['\\', '/']).to_lowercase();
    key(a) == key(b)
}

struct Finder<'a> { user: &'a Path, var: &'a dyn Fn(&str) -> Option<OsString> }

impl Finder<'_> {
    /// An absolute folder named by a variable. `~` and `%NAME%` are expanded; a relative one counts as unset.
    fn dir(&self, name: &str) -> Option<PathBuf> {
        let raw = (self.var)(name)?.to_string_lossy().trim().trim_matches('"').to_owned();
        let mut out = String::new();
        let mut rest = raw.as_str();
        while let Some((before, after)) = rest.split_once('%') {
            out.push_str(before);
            match after.split_once('%').and_then(|(n, tail)| Some(((self.var)(n)?, tail))) {
                Some((value, tail)) => { out.push_str(&value.to_string_lossy()); rest = tail; }
                None => { out.push('%'); rest = after; }
            }
        }
        out.push_str(rest);
        let path = match out.strip_prefix('~') {
            Some("") => self.user.to_path_buf(),
            Some(tail) if tail.starts_with(['/', '\\']) => self.user.join(&tail[1..]),
            _ => PathBuf::from(out),
        };
        path.is_absolute().then_some(path)
    }

    /// `main`, then every other folder that `holds` says is a home of the same agent.
    fn all(&self, main: PathBuf, prefix: &str, holds: &dyn Fn(&Path) -> bool) -> Vec<PathBuf> {
        let mut out = vec![main];
        let add = |out: &mut Vec<PathBuf>, dir: PathBuf| if !out.iter().any(|d| same(d, &dir)) { out.push(dir); };
        let mut roots = vec![self.user.to_path_buf()];
        if let Some(p) = out[0].parent().filter(|p| !same(p, self.user)) { roots.push(p.into()); }
        for root in roots {
            for dir in children(&root) {
                let name = dir.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
                if !name.trim_start_matches('.').starts_with(prefix) || !dir.is_dir() { continue; }
                if holds(&dir) { add(&mut out, dir); } else { for sub in children(&dir).into_iter().filter(|d| holds(d)) { add(&mut out, sub); } }
            }
        }
        out
    }
    fn codex(&self) -> Vec<PathBuf> {
        self.all(self.dir("CODEX_HOME").unwrap_or_else(|| self.user.join(".codex")), "codex", &|d| d.join("auth.json").is_file() || d.join("sessions").is_dir())
    }
    fn claude(&self) -> Vec<PathBuf> {
        self.all(self.dir("CLAUDE_CONFIG_DIR").unwrap_or_else(|| self.user.join(".claude")), "claude", &|d| d.join(".credentials.json").is_file() || d.join("projects").is_dir())
    }
    fn hermes(&self) -> PathBuf {
        let fallback = self.user.join("AppData").join("Local").join("hermes");
        // A variable naming one profile still belongs to the root that holds all of them.
        let named = self.dir("HERMES_HOME").map(|d| match d.parent() {
            Some(p) if p.file_name().is_some_and(|n| n.eq_ignore_ascii_case("profiles")) => p.parent().unwrap_or(&d).into(),
            _ => d,
        });
        [named, self.dir("LOCALAPPDATA").map(|d| d.join("hermes")), Some(fallback.clone()), Some(self.user.join(".hermes"))].into_iter().flatten()
            .find(|d| d.join("state.db").is_file() || d.join("profiles").is_dir()).unwrap_or(fallback)
    }
    /// ZCode reads HOME before USERPROFILE and lets the user move its data in the settings.
    fn zcode(&self) -> PathBuf {
        let homes = [self.dir("HOME"), Some(self.user.to_path_buf())].into_iter().flatten();
        let moved = homes.clone().filter_map(|h| {
            let v: serde_json::Value = serde_json::from_slice(&fs::read(h.join(".zcode").join("v2").join("setting.json")).ok()?).ok()?;
            Some(PathBuf::from(v["dataBaseDir"].as_str()?.trim())).filter(|p| p.is_absolute())
        }).collect::<Vec<_>>();
        homes.chain(moved).map(|h| h.join(".zcode").join("cli")).find(|d| d.join("db").join("db.sqlite").is_file() || d.join("agents").is_dir())
            .unwrap_or_else(|| self.user.join(".zcode").join("cli"))
    }
    fn dsh(&self) -> PathBuf { self.dir("DSH_HOME").unwrap_or_else(|| self.user.join(".dsh")) }
    /// The international build keeps its data in a folder of its own.
    fn workbuddy(&self) -> Vec<PathBuf> {
        let mut out = vec![self.dir("WORKBUDDY_CONFIG_DIR").unwrap_or_else(|| self.user.join(".workbuddy"))];
        for d in [".workbuddy", ".workbuddy-ai"].map(|n| self.user.join(n)) { if d.is_dir() && !out.iter().any(|o| same(o, &d)) { out.push(d); } }
        out
    }
    fn data(&self, app: &str, file: &str) -> Vec<PathBuf> {
        [self.dir("APPDATA"), self.dir("XDG_DATA_HOME"), Some(self.user.join(".local").join("share")), self.dir("LOCALAPPDATA")].into_iter().flatten()
            .map(|d| d.join(app).join(file)).collect()
    }
    fn pi(&self) -> Vec<PathBuf> {
        let mut out = vec![self.user.join(".pi").join("agent").join("sessions"), self.user.join(".omp").join("agent").join("sessions")];
        if let Some(d) = self.dir("PI_CODING_AGENT_DIR") { out.extend([d.join("sessions"), d]); }
        out.extend(self.dir("PI_CODING_AGENT_SESSION_DIR"));
        out
    }
}

fn children(dir: &Path) -> Vec<PathBuf> {
    let mut out: Vec<_> = fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).collect();
    out.sort();
    out
}

fn find<T>(user: &Path, read: impl FnOnce(&Finder) -> T) -> T {
    let own = env::var_os("USERPROFILE").is_some_and(|u| same(Path::new(&u), user));
    read(&Finder { user, var: &|name| if own { env::var_os(name).filter(|v| !v.is_empty()) } else { None } })
}

/// Codex folders, the one Codex itself uses first.
pub fn codex(user: &Path) -> Vec<PathBuf> { find(user, |f| f.codex()) }
/// Claude Code folders, the one Claude Code itself uses first.
pub fn claude(user: &Path) -> Vec<PathBuf> { find(user, |f| f.claude()) }
pub fn hermes(user: &Path) -> PathBuf { find(user, |f| f.hermes()) }
/// ZCode's `cli` folder.
pub fn zcode(user: &Path) -> PathBuf { find(user, |f| f.zcode()) }
pub fn dsh(user: &Path) -> PathBuf { find(user, |f| f.dsh()) }
pub fn workbuddy(user: &Path) -> Vec<PathBuf> { find(user, |f| f.workbuddy()) }
/// Possible places of `<app>/<file>` in the data folders of command line tools.
pub fn data(user: &Path, app: &str, file: &str) -> Vec<PathBuf> { find(user, |f| f.data(app, file)) }
pub fn pi(user: &Path) -> Vec<PathBuf> { find(user, |f| f.pi()) }

/// The folder a variable names for the signed-in user, if it names one.
pub fn variable(user: &Path, var: &str) -> Option<PathBuf> { find(user, |f| f.dir(var)) }
/// The folder a variable names, else `default` below the user's own (`""` for that folder itself).
pub fn named(user: &Path, var: &str, default: &str) -> PathBuf { variable(user, var).unwrap_or_else(|| if default.is_empty() { user.into() } else { user.join(default) }) }
pub fn roaming(user: &Path) -> PathBuf { variable(user, "APPDATA").unwrap_or_else(|| user.join("AppData").join("Roaming")) }
/// Claude Code folders that Claude Desktop makes for its Cowork sessions, one each.
pub fn cowork(user: &Path) -> Vec<PathBuf> {
    let local = variable(user, "LOCALAPPDATA").unwrap_or_else(|| user.join("AppData").join("Local"));
    let packaged = children(&local.join("Packages")).into_iter().filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("Claude_"))).map(|p| p.join("LocalCache").join("Roaming").join("Claude"));
    let mut level: Vec<_> = ["Claude", "Claude-3p"].map(|n| roaming(user).join(n)).into_iter().chain(packaged).chain(children(&local.join("Claude-Data"))).map(|d| d.join("local-agent-mode-sessions")).collect();
    for _ in 0..3 { level = level.iter().flat_map(|d| children(d)).filter(|d| d.is_dir()).collect(); }
    level.into_iter().map(|d| d.join(".claude")).filter(|d| d.join("projects").is_dir()).collect()
}

/// An installed program by file name, from the uninstall entries installers leave in the registry.
pub fn installed_program(exe: &str) -> Option<PathBuf> {
    use std::os::windows::process::CommandExt;
    const NO_WINDOW: u32 = 0x0800_0000;
    const LIST: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall";
    [format!(r"HKCU\{LIST}"), format!(r"HKLM\{LIST}"), r"HKLM\SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall".into()].iter().find_map(|key| {
        let out = std::process::Command::new("reg").args(["query", key, "/s", "/v", "DisplayIcon"]).creation_flags(NO_WINDOW).output().ok()?;
        String::from_utf8_lossy(&out.stdout).lines().find_map(|l| icon_program(l, exe)).filter(|p| p.is_file())
    })
}
/// `    DisplayIcon    REG_SZ    D:\Apps\X\X.exe,0`; the program sits in the folder of its icon or uninstaller.
fn icon_program(line: &str, exe: &str) -> Option<PathBuf> {
    let value = line.split_once("REG_SZ").or_else(|| line.split_once("REG_EXPAND_SZ"))?.1.trim();
    let value = value.rsplit_once(',').filter(|(_, n)| n.trim().parse::<i32>().is_ok()).map_or(value, |(p, _)| p);
    let path = PathBuf::from(value.trim().trim_matches('"'));
    path.file_name()?.eq_ignore_ascii_case(exe).then_some(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    struct Pc { root: PathBuf, vars: HashMap<&'static str, String> }
    impl Pc {
        fn new(name: &str) -> Self {
            let root = env::temp_dir().join(format!("xy-homes-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(root.join("user")).unwrap();
            Self { root, vars: HashMap::new() }
        }
        fn put(&self, file: &str) -> PathBuf { let p = self.root.join(file); fs::create_dir_all(p.parent().unwrap()).unwrap(); fs::write(&p, "{}").unwrap(); p }
        fn set(&mut self, name: &'static str, dir: &str) { self.vars.insert(name, self.root.join(dir).to_string_lossy().into_owned()); }
        fn ask<T>(&self, read: impl FnOnce(&Finder) -> T) -> T {
            read(&Finder { user: &self.root.join("user"), var: &|n| self.vars.get(n).map(OsString::from) })
        }
        fn dirs(&self, names: &[&str]) -> Vec<PathBuf> { names.iter().map(|n| self.root.join(n)).collect() }
    }
    impl Drop for Pc { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.root); } }

    #[test]
    fn plain_computer_uses_defaults() {
        let pc = Pc::new("plain");
        assert_eq!(pc.ask(|f| f.codex()), pc.dirs(&["user/.codex"]));
        assert_eq!(pc.ask(|f| f.claude()), pc.dirs(&["user/.claude"]));
        assert_eq!(pc.ask(|f| f.hermes()), pc.root.join("user/AppData/Local/hermes"));
        assert_eq!(pc.ask(|f| f.zcode()), pc.root.join("user/.zcode/cli"));
        assert_eq!(pc.ask(|f| f.dsh()), pc.root.join("user/.dsh"));
    }
    #[test]
    fn moved_homes_come_first_and_accounts_are_found() {
        let mut pc = Pc::new("moved");
        for f in ["tools/codex/auth.json", "tools/codex-old/sessions/x", "user/.codex/auth.json", "user/.codex-profiles/work/auth.json", "user/.codex-session-delete/settings.json",
            "user/.claude-work/projects/p", "user/.claude-router/config.json"] { pc.put(f); }
        pc.set("CODEX_HOME", "tools/codex");
        assert_eq!(pc.ask(|f| f.codex()), pc.dirs(&["tools/codex", "user/.codex", "user/.codex-profiles/work", "tools/codex-old"]));
        assert_eq!(pc.ask(|f| f.claude()), pc.dirs(&["user/.claude", "user/.claude-work"]));
    }
    #[test]
    fn variables_are_expanded_and_relative_ones_ignored() {
        let mut pc = Pc::new("vars");
        pc.vars.insert("CODEX_HOME", "codex".into());
        pc.vars.insert("CLAUDE_CONFIG_DIR", "~/cc".into());
        pc.set("BASE", "base");
        pc.vars.insert("DSH_HOME", r"%BASE%\dsh".into());
        assert_eq!(pc.ask(|f| f.codex())[0], pc.root.join("user/.codex"));
        assert_eq!(pc.ask(|f| f.claude())[0], pc.root.join("user/cc"));
        assert_eq!(pc.ask(|f| f.dsh()), pc.root.join("base/dsh"));
    }
    #[test]
    fn hermes_profile_and_moved_zcode() {
        let mut pc = Pc::new("hermes");
        pc.put("h/state.db"); pc.put("h/profiles/a/state.db"); pc.put("z/.zcode/cli/db/db.sqlite");
        pc.set("HERMES_HOME", "h/profiles/a");
        assert_eq!(pc.ask(|f| f.hermes()), pc.root.join("h"));
        let setting = pc.put("user/.zcode/v2/setting.json");
        fs::write(setting, serde_json::json!({"dataBaseDir": pc.root.join("z")}).to_string()).unwrap();
        assert_eq!(pc.ask(|f| f.zcode()), pc.root.join("z/.zcode/cli"));
    }
    #[test]
    fn registry_icon() {
        assert_eq!(icon_program(r"    DisplayIcon    REG_SZ    D:\Apps\AG\Antigravity.exe,0", "antigravity.exe"), Some(r"D:\Apps\AG\Antigravity.exe".into()));
        assert_eq!(icon_program(r#"    DisplayIcon    REG_SZ    "D:\Apps\AG\unins.exe""#, "antigravity.exe"), None);
    }
}
