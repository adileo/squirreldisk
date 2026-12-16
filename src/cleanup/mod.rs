//! What can be deleted to free space: caches, logs, temporary files and other
//! things programs make again, found in a scanned tree by built-in rules.
//!
//! The rules are `assets/cleanup/*.json`:
//!
//! ```json
//! {"os": "windows", "rules": [{"name": "Xcode", "os": "macos", "review": true,
//!   "build": ["~/Library/Developer/Xcode/Archives/*"]}]}
//! ```
//!
//! - `cache`, `logs`, `temp`, `crash`, `build`, `trash`: the keys of that kind.
//! - `os`: `macos`, `linux`, `windows` or `unix` (both of the first two); on the
//!   file, it is the default of every rule.
//! - `review`: never picked by itself, it may hold something wanted.
//! - `beside`: a file that must be next to what is found (`package.json` beside
//!   `node_modules`); `contains`: a file that must be inside it. Both are looked
//!   for on disk, as small files are folded in the tree.
//! - `except`: keys under which the rule finds nothing.
//!
//! A key is an absolute path with `/` between names, starting with `/`, `~`,
//! `$XDG_CACHE_HOME`, `$XDG_CONFIG_HOME`, `$XDG_DATA_HOME` or a Windows folder
//! such as `%LocalAppData%`. Within a name `*`, `?` and `[0-9]` work as in a
//! shell, and a name `**` stands for any number of folders. A key ending in `/`
//! finds folders, one starting with `f:` finds files, any other finds both.
//! Names are compared ignoring case on macOS and Windows.
//!
//! Finding deletes nothing: [`crate::safety`] still has the last word, and every
//! deletion is confirmed by the user.

use crate::safety::Os;
use crate::tree::{Kind, Tree};
use serde::Deserialize;
use std::collections::HashMap;
use std::path::Path;
use std::sync::OnceLock;

const COMMON: &str = include_str!("../../assets/cleanup/common.json");
#[cfg(any(windows, test))]
const WINDOWS: &str = include_str!("../../assets/cleanup/windows.json");

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash, PartialOrd, Ord)]
pub enum What {
    Cache,
    Logs,
    Temp,
    Crash,
    Build,
    Trash,
}

impl What {
    pub const ALL: [What; 6] = [What::Cache, What::Temp, What::Logs, What::Crash, What::Build, What::Trash];
}

pub struct Rule {
    pub name: String,
    pub review: bool,
    beside: Option<String>,
    contains: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Want {
    Any,
    Dir,
    File,
}

enum Comp {
    /// `**`
    Deep,
    /// A name or a pattern (lowercase when names ignore case).
    Name { pat: Box<[u8]>, literal: bool },
}

struct Pat {
    comps: Vec<Comp>,
    want: Want,
    rule: u32,
    what: What,
    /// An `except` key: the rule finds nothing under it.
    deny: bool,
}

pub struct Rules {
    rules: Vec<Rule>,
    pats: Vec<Pat>,
    fold_case: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hit {
    pub node: u32,
    pub rule: u32,
    pub what: What,
}

/// What the rules found in one tree.
pub struct Matches {
    pub hits: Vec<Hit>,
    /// [`Tree::version`] when they were found.
    pub version: u64,
    marked: Vec<u64>,
    by_node: HashMap<u32, usize>,
}

impl Matches {
    fn new(hits: Vec<Hit>, t: &Tree) -> Matches {
        let mut marked = vec![0u64; t.nodes.len().div_ceil(64)];
        let mut by_node = HashMap::with_capacity(hits.len());
        for (i, h) in hits.iter().enumerate() {
            marked[h.node as usize / 64] |= 1 << (h.node % 64);
            by_node.insert(h.node, i);
        }
        Matches { hits, version: t.version, marked, by_node }
    }

    /// The hit `node` is in: its own, or one of a folder around it.
    pub fn hit(&self, t: &Tree, node: u32) -> Option<&Hit> {
        if self.hits.is_empty() {
            return None;
        }
        let mut cur = node;
        while cur != crate::tree::NONE && (cur as usize) < t.nodes.len() {
            let i = cur as usize;
            if i / 64 < self.marked.len() && self.marked[i / 64] & (1 << (i % 64)) != 0 {
                return self.by_node.get(&cur).map(|&h| &self.hits[h]);
            }
            cur = t.get(cur).parent;
        }
        None
    }
}

/// Where the folders the keys start from are.
pub struct Env {
    pub os: Os,
    home: Option<String>,
    /// Lowercase name → its folders (`%ProgramFiles%` is two on 64-bit Windows).
    vars: HashMap<String, Vec<String>>,
}

impl Env {
    pub fn current() -> Env {
        let home = crate::settings::home_dir().map(|h| h.to_string_lossy().into_owned());
        let get = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        Env::new(Os::current(), home, get)
    }

    /// `var` reads an environment variable.
    pub fn new(os: Os, home: Option<String>, var: impl Fn(&str) -> Option<String>) -> Env {
        let mut vars: HashMap<String, Vec<String>> = HashMap::new();
        let mut set = |name: &str, values: Vec<Option<String>>| {
            let mut v: Vec<String> = Vec::new();
            for x in values.into_iter().flatten() {
                if !v.iter().any(|y| y.eq_ignore_ascii_case(&x)) {
                    v.push(x);
                }
            }
            if !v.is_empty() {
                vars.insert(name.to_ascii_lowercase(), v);
            }
        };
        let h = |rest: &str| home.as_ref().map(|h| format!("{h}/{rest}"));
        if os == Os::Windows {
            for k in ["LocalAppData", "AppData", "ProgramData", "UserProfile", "Public", "Temp", "UserName"] {
                set(k, vec![var(k)]);
            }
            set("UserProfile", vec![home.clone(), var("UserProfile")]);
            set("ProgramFiles", vec![var("ProgramFiles"), var("ProgramFiles(x86)"), var("ProgramW6432")]);
            set("CommonProgramFiles", vec![var("CommonProgramFiles"), var("CommonProgramFiles(x86)"), var("CommonProgramW6432")]);
            set("WinDir", vec![var("SystemRoot"), var("WinDir")]);
            set("SystemDrive", vec![var("SystemDrive")]);
            set("LocalLowAppData", vec![h("AppData/LocalLow")]);
            set("Documents", vec![h("Documents")]);
        } else {
            set("XDG_CACHE_HOME", vec![var("XDG_CACHE_HOME").or_else(|| h(".cache"))]);
            set("XDG_CONFIG_HOME", vec![var("XDG_CONFIG_HOME").or_else(|| h(".config"))]);
            set("XDG_DATA_HOME", vec![var("XDG_DATA_HOME").or_else(|| h(".local/share"))]);
        }
        Env { os, home, vars }
    }

    fn fits(&self, os: &str) -> bool {
        match os {
            "macos" => self.os == Os::Mac,
            "linux" => self.os == Os::Linux,
            "windows" => self.os == Os::Windows,
            "unix" => self.os != Os::Windows,
            _ => false,
        }
    }

    /// The absolute paths a key stands for, as lists of names.
    fn expand(&self, key: &str) -> Vec<Vec<String>> {
        let names = |p: &str| -> Vec<String> { p.split(['/', '\\']).filter(|c| !c.is_empty()).map(str::to_string).collect() };
        let (heads, rest): (Vec<String>, &str) = if let Some(r) = key.strip_prefix('~') {
            (self.home.iter().cloned().collect(), r)
        } else if let Some(r) = key.strip_prefix('$') {
            let end = r.find('/').unwrap_or(r.len());
            (self.vars.get(&r[..end].to_ascii_lowercase()).cloned().unwrap_or_default(), &r[end..])
        } else if let Some(r) = key.strip_prefix('%') {
            let Some(end) = r.find('%') else { return Vec::new() };
            (self.vars.get(&r[..end].to_ascii_lowercase()).cloned().unwrap_or_default(), &r[end + 1..])
        } else if key.starts_with('/') && self.os != Os::Windows {
            (vec![String::new()], key)
        } else {
            return Vec::new();
        };
        heads.iter().map(|h| names(&format!("{h}/{rest}"))).filter(|n| !n.is_empty()).collect()
    }
}

#[derive(Deserialize)]
struct FileJson {
    #[serde(default)]
    os: Option<String>,
    rules: Vec<RuleJson>,
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct RuleJson {
    name: String,
    os: Option<String>,
    review: bool,
    cache: Vec<String>,
    logs: Vec<String>,
    temp: Vec<String>,
    crash: Vec<String>,
    build: Vec<String>,
    trash: Vec<String>,
    beside: Option<String>,
    contains: Option<String>,
    except: Vec<String>,
}

impl Rules {
    /// The rules built into the app, for this computer.
    pub fn builtin() -> &'static Rules {
        static RULES: OnceLock<Rules> = OnceLock::new();
        RULES.get_or_init(|| {
            #[cfg(windows)]
            let files = [COMMON, WINDOWS];
            #[cfg(not(windows))]
            let files = [COMMON];
            Rules::compile(&files, &Env::current())
        })
    }

    pub fn rule(&self, i: u32) -> &Rule {
        &self.rules[i as usize]
    }

    pub fn compile(files: &[&str], env: &Env) -> Rules {
        let fold_case = env.os != Os::Linux;
        let mut out = Rules { rules: Vec::new(), pats: Vec::new(), fold_case };
        for text in files {
            let Ok(file) = serde_json::from_str::<FileJson>(text) else { continue };
            for r in file.rules {
                if !r.os.as_deref().or(file.os.as_deref()).is_none_or(|os| env.fits(os)) {
                    continue;
                }
                let id = out.rules.len() as u32;
                let before = out.pats.len();
                let kinds = [(What::Cache, &r.cache), (What::Logs, &r.logs), (What::Temp, &r.temp), (What::Crash, &r.crash), (What::Build, &r.build), (What::Trash, &r.trash)];
                for (what, keys) in kinds {
                    for key in keys {
                        out.add(env, key, id, what, false);
                    }
                }
                if out.pats.len() == before {
                    continue;
                }
                for key in &r.except {
                    out.add(env, key, id, What::Cache, true);
                }
                out.rules.push(Rule { name: r.name, review: r.review, beside: r.beside, contains: r.contains });
            }
        }
        out
    }

    fn add(&mut self, env: &Env, key: &str, rule: u32, what: What, deny: bool) {
        let (key, files) = match key.strip_prefix("f:") {
            Some(k) => (k, true),
            None => (key, false),
        };
        let want = if files {
            Want::File
        } else if key.ends_with('/') {
            Want::Dir
        } else {
            Want::Any
        };
        for names in env.expand(key) {
            // a key as wide as a whole drive or home is never one to clean
            if !deny && names.len() < 2 {
                continue;
            }
            let comps = names
                .iter()
                .map(|n| {
                    if n == "**" {
                        Comp::Deep
                    } else {
                        let n = if self.fold_case { n.to_ascii_lowercase() } else { n.clone() };
                        let literal = !n.contains(['*', '?', '[']);
                        Comp::Name { pat: n.into_bytes().into_boxed_slice(), literal }
                    }
                })
                .collect();
            self.pats.push(Pat { comps, want, rule, what, deny });
        }
    }

    /// Finds what the rules match in a local tree, leaving out what
    /// [`crate::safety`] would refuse to delete.
    pub fn find(&self, t: &Tree) -> Matches {
        self.find_with(t, &crate::safety::Rules::current())
    }

    fn find_with(&self, t: &Tree, safety: &crate::safety::Rules) -> Matches {
        let mut hits = Vec::new();
        let mut states: Vec<St> = Vec::new();
        for i in 0..self.pats.len() {
            self.push(&mut states, St { pat: i as u32, pos: 0 });
        }
        // the root's own path: what ends above it finds nothing, an `except` still counts
        let mut done = Vec::new();
        for name in t.root_path.split(['/', '\\']).filter(|c| !c.is_empty()) {
            let mut next = Vec::new();
            self.step(&states, name.as_bytes(), &mut next);
            self.settle(&mut next, &mut done);
            states = next;
        }
        let mut stack = vec![(t.root, states)];
        while let Some((node, states)) = stack.pop() {
            for c in t.children(node) {
                let n = t.get(c);
                if !matches!(n.kind, Kind::Dir | Kind::File) {
                    continue;
                }
                let mut next = Vec::new();
                self.step(&states, n.name.as_bytes(), &mut next);
                self.settle(&mut next, &mut done);
                if let Some(p) = done.iter().map(|&p| &self.pats[p as usize]).find(|p| self.fits(t, c, p)) {
                    if !safety.check(&t.path(c)).is_forbidden() {
                        hits.push(Hit { node: c, rule: p.rule, what: p.what });
                    }
                    continue;
                }
                if !next.is_empty() && n.kind == Kind::Dir {
                    stack.push((c, next));
                }
            }
        }
        Matches::new(hits, t)
    }

    fn push(&self, out: &mut Vec<St>, st: St) {
        out.push(st);
        if let Some(Comp::Deep) = self.pats[st.pat as usize].comps.get(st.pos as usize) {
            self.push(out, St { pat: st.pat, pos: st.pos + 1 });
        }
    }

    /// The states after one more name.
    fn step(&self, states: &[St], name: &[u8], out: &mut Vec<St>) {
        for &st in states {
            match self.pats[st.pat as usize].comps.get(st.pos as usize) {
                Some(Comp::Deep) => self.push(out, st),
                Some(Comp::Name { pat, literal }) => {
                    let hit = if *literal {
                        if self.fold_case { pat.eq_ignore_ascii_case(name) } else { **pat == *name }
                    } else {
                        glob(pat, name, self.fold_case)
                    };
                    if hit {
                        self.push(out, St { pat: st.pat, pos: st.pos + 1 });
                    }
                }
                None => {}
            }
        }
        out.sort_unstable();
        out.dedup();
    }

    /// Takes the finished keys out of `next`: `done` gets the ones that found
    /// something, and an `except` that ends here stops its rule below.
    fn settle(&self, next: &mut Vec<St>, done: &mut Vec<u32>) {
        done.clear();
        let mut denied: Vec<u32> = Vec::new();
        for s in next.iter() {
            let p = &self.pats[s.pat as usize];
            if s.pos as usize == p.comps.len() {
                if p.deny {
                    denied.push(p.rule);
                } else {
                    done.push(s.pat);
                }
            }
        }
        if !denied.is_empty() {
            done.retain(|&p| !denied.contains(&self.pats[p as usize].rule));
        }
        next.retain(|s| {
            let p = &self.pats[s.pat as usize];
            (s.pos as usize) < p.comps.len() && !denied.contains(&p.rule)
        });
    }

    fn fits(&self, t: &Tree, node: u32, p: &Pat) -> bool {
        let n = t.get(node);
        let kind = match p.want {
            Want::Any => true,
            Want::Dir => n.kind == Kind::Dir,
            Want::File => n.kind == Kind::File,
        };
        if !kind {
            return false;
        }
        let rule = &self.rules[p.rule as usize];
        if rule.beside.is_none() && rule.contains.is_none() {
            return true;
        }
        let path = t.path_buf(node);
        let beside = rule.beside.as_deref().is_none_or(|f| path.parent().is_some_and(|d| has_file(d, f, self.fold_case)));
        beside && rule.contains.as_deref().is_none_or(|f| has_file(&path, f, self.fold_case))
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
struct St {
    pat: u32,
    pos: u16,
}

fn has_file(dir: &Path, name: &str, fold_case: bool) -> bool {
    if !name.contains(['*', '?', '[']) {
        return dir.join(name).is_file();
    }
    let pat = if fold_case { name.to_ascii_lowercase() } else { name.to_string() };
    std::fs::read_dir(dir).is_ok_and(|rd| rd.flatten().any(|e| glob(pat.as_bytes(), e.file_name().to_string_lossy().as_bytes(), fold_case)))
}

/// Shell-style match of one name: `*`, `?`, `[a-z]`, `[!a-z]`. With
/// `fold_case` the pattern must be lowercase already.
fn glob(p: &[u8], s: &[u8], fold_case: bool) -> bool {
    let low = |c: u8| if fold_case { c.to_ascii_lowercase() } else { c };
    let (mut pi, mut si) = (0, 0);
    let (mut star, mut mark) = (usize::MAX, 0);
    while si < s.len() {
        let c = low(s[si]);
        let step = match p.get(pi) {
            Some(b'*') => {
                star = pi;
                mark = si;
                pi += 1;
                continue;
            }
            Some(b'?') => Some(pi + 1),
            Some(b'[') => match class(p, pi, c) {
                Some((true, next)) => Some(next),
                Some((false, _)) => None,
                None => (c == b'[').then_some(pi + 1),
            },
            Some(&x) => (x == c).then_some(pi + 1),
            None => None,
        };
        match step {
            Some(next) => {
                pi = next;
                si += 1;
            }
            None if star != usize::MAX => {
                pi = star + 1;
                mark += 1;
                si = mark;
            }
            None => return false,
        }
    }
    p[pi..].iter().all(|&c| c == b'*')
}

/// `[…]` starting at `p[start]`: whether `c` is in it, and where it ends.
fn class(p: &[u8], start: usize, c: u8) -> Option<(bool, usize)> {
    let mut i = start + 1;
    let negate = matches!(p.get(i), Some(b'!' | b'^'));
    if negate {
        i += 1;
    }
    let first = i;
    let mut found = false;
    while i < p.len() {
        if p[i] == b']' && i > first {
            return Some((found != negate, i + 1));
        }
        if i + 2 < p.len() && p[i + 1] == b'-' && p[i + 2] != b']' {
            found |= (p[i]..=p[i + 2]).contains(&c);
            i += 3;
        } else {
            found |= p[i] == c;
            i += 1;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tree::Source;

    fn mac() -> Env {
        Env::new(Os::Mac, Some("/Users/ann".into()), |_| None)
    }

    fn windows() -> Env {
        let vars = |k: &str| {
            Some(match k {
                "LocalAppData" => r"C:\Users\ann\AppData\Local",
                "AppData" => r"C:\Users\ann\AppData\Roaming",
                "ProgramFiles" | "ProgramW6432" => r"C:\Program Files",
                "ProgramFiles(x86)" => r"C:\Program Files (x86)",
                "ProgramData" => r"C:\ProgramData",
                "SystemRoot" => r"C:\Windows",
                "SystemDrive" => "C:",
                _ => return None,
            })
            .map(str::to_string)
        };
        Env::new(Os::Windows, Some(r"C:\Users\ann".into()), vars)
    }

    /// A tree from `/`-separated paths; a trailing `/` makes a folder.
    fn tree(root: &str, paths: &[&str]) -> Tree {
        let mut t = Tree::new(root, root, Source::Local);
        for p in paths {
            let mut cur = t.root;
            let names: Vec<&str> = p.trim_end_matches('/').split('/').collect();
            for (i, name) in names.iter().enumerate() {
                let file = i == names.len() - 1 && !p.ends_with('/');
                cur = match t.find_child(cur, name) {
                    Some(c) => c,
                    None if file => t.add_child_sized(cur, name, Kind::File, 10, 1),
                    None => t.add_child(cur, name, Kind::Dir, 0, 0),
                };
            }
        }
        t
    }

    fn found(rules: &Rules, t: &Tree) -> Vec<String> {
        let safety = crate::safety::Rules::for_os(Os::current(), Some("/Users/ann"));
        let mut v: Vec<String> = rules.find_with(t, &safety).hits.iter().map(|h| format!("{} {:?} {}", t.rel_components(h.node).join("/"), h.what, rules.rule(h.rule).name)).collect();
        v.sort();
        v
    }

    #[test]
    fn globs() {
        assert!(glob(b"*.log", b"a.log", false));
        assert!(glob(b"*.log", b"A.LOG", true));
        assert!(!glob(b"*.log", b"a.logx", false));
        assert!(glob(b"*cache*", b"gpucache", false));
        assert!(glob(b"chrome*", b"chrome", false));
        assert!(glob(b"*.[0-9]", b"syslog.1", false));
        assert!(!glob(b"*.[0-9]", b"syslog.a", false));
        assert!(glob(b"[!a]x", b"bx", false) && !glob(b"[!a]x", b"ax", false));
        assert!(glob(b"a?c", b"abc", false) && !glob(b"a?c", b"ac", false));
        assert!(glob(b"*a*b", b"xxaxxab", false));
    }

    #[test]
    fn folders_files_and_children() {
        let rules = Rules::compile(
            &[r#"{"rules": [
                {"name": "A", "cache": ["~/Library/Caches/*"], "logs": ["f:~/Library/Logs/*.log"]},
                {"name": "B", "temp": ["~/tmp-stuff/"]}
            ]}"#],
            &mac(),
        );
        let t = tree(
            "/",
            &["Users/ann/Library/Caches/com.app/", "Users/ann/Library/Caches/blob", "Users/ann/Library/Logs/x.log", "Users/ann/Library/Logs/keep.txt", "Users/ann/Library/Logs/dir.log/", "Users/ann/tmp-stuff/", "Users/ann/tmp-stuff2/", "Users/bob/Library/Caches/x/"],
        );
        assert_eq!(found(&rules, &t), ["Users/ann/Library/Caches/blob Cache A", "Users/ann/Library/Caches/com.app Cache A", "Users/ann/Library/Logs/x.log Logs A", "Users/ann/tmp-stuff Temp B"]);
        // the same from a scan of the home folder, or of the caches themselves
        let t = tree("/Users/ann", &["Library/Caches/com.app/", "Documents/a/"]);
        assert_eq!(found(&rules, &t), ["Library/Caches/com.app Cache A"]);
        let t = tree("/Users/ann/Library/Caches", &["com.app/"]);
        assert_eq!(found(&rules, &t), ["com.app Cache A"]);
    }

    #[test]
    fn deep_keys_stop_at_what_they_find_and_at_exceptions() {
        let rules = Rules::compile(&[r#"{"rules": [{"name": "npm", "build": ["~/**/node_modules/"], "except": ["~/.*/", "~/Library/"]}]}"#], &mac());
        let t = tree(
            "/Users",
            &["ann/p/node_modules/x/node_modules/", "ann/a/b/c/node_modules/", "ann/.nvm/node_modules/", "ann/Library/x/node_modules/", "ann/node_modules", "bob/node_modules/"],
        );
        assert_eq!(found(&rules, &t), ["ann/a/b/c/node_modules Build npm", "ann/p/node_modules Build npm"]);
        // an exception above the scanned folder still counts
        let t = tree("/Users/ann/Library", &["x/node_modules/"]);
        assert!(found(&rules, &t).is_empty());
    }

    #[test]
    fn beside_and_contains_look_on_disk() {
        let dir = std::env::temp_dir().join(format!("sd-cleanup-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for d in ["p/node_modules", "q/node_modules", "v/.venv", "w/.venv"] {
            std::fs::create_dir_all(dir.join(d)).unwrap();
        }
        std::fs::write(dir.join("p/package.json"), "{}").unwrap();
        std::fs::write(dir.join("v/.venv/pyvenv.cfg"), "").unwrap();
        let home = dir.to_string_lossy().into_owned();
        let env = Env::new(Os::current(), Some(home.clone()), |_| None);
        let rules = Rules::compile(&[r#"{"rules": [{"name": "npm", "build": ["~/**/node_modules/"], "beside": "package.json"}, {"name": "py", "build": ["~/**/.venv/"], "contains": "pyvenv.cfg"}]}"#], &env);
        let t = tree(&home, &["p/node_modules/", "q/node_modules/", "v/.venv/", "w/.venv/"]);
        assert_eq!(found(&rules, &t), ["p/node_modules Build npm", "v/.venv Build py"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn windows_folders_and_case() {
        let rules = Rules::compile(&[r#"{"os": "windows", "rules": [{"name": "Chrome", "cache": ["%LocalAppData%/Google/Chrome*/User Data/*/*Cache*/"]}, {"name": "Games", "logs": ["f:%ProgramFiles%/Game/**/*.log"]}]}"#], &windows());
        let t = tree(
            "C:\\",
            &["Users/ann/AppData/Local/Google/Chrome/User Data/Default/GPUCache/", "Users/ann/AppData/Local/Google/Chrome/User Data/Default/History", "Program Files (x86)/Game/a/b/RUN.LOG", "Program Files/Game/x.txt"],
        );
        assert_eq!(found(&rules, &t), ["Program Files (x86)/Game/a/b/RUN.LOG Logs Games", "Users/ann/AppData/Local/Google/Chrome/User Data/Default/GPUCache Cache Chrome"]);
        // the same rules mean nothing on a Mac
        assert!(Rules::compile(&[r#"{"os": "windows", "rules": [{"name": "x", "cache": ["%LocalAppData%/x/"]}]}"#], &mac()).pats.is_empty());
    }

    #[test]
    fn marks_reach_inside_what_is_found() {
        let rules = Rules::compile(&[r#"{"rules": [{"name": "A", "cache": ["~/c/"]}]}"#], &mac());
        let t = tree("/Users/ann", &["c/a/b", "d/e"]);
        let m = rules.find_with(&t, &crate::safety::Rules::for_os(Os::Mac, None));
        // looked up by name: the tree's separator is the system's
        let at = |names: &[&str]| names.iter().fold(t.root, |n, name| t.find_child(n, name).unwrap());
        let (inner, other) = (at(&["c", "a", "b"]), at(&["d", "e"]));
        assert_eq!(m.hit(&t, inner).map(|h| t.rel_components(h.node).join("/")), Some("c".into()));
        assert!(m.hit(&t, other).is_none());
    }

    #[test]
    fn builtin_rules_parse_and_are_safe() {
        for (env, files) in [(mac(), vec![COMMON]), (Env::new(Os::Linux, Some("/home/ann".into()), |_| None), vec![COMMON]), (windows(), vec![COMMON, WINDOWS])] {
            for f in &files {
                let parsed: FileJson = serde_json::from_str(f).unwrap_or_else(|e| panic!("{e}"));
                assert!(!parsed.rules.is_empty());
            }
            let rules = Rules::compile(&files, &env);
            assert!(rules.rules.len() > 10, "{:?}: {} rules", env.os, rules.rules.len());
            // nothing that would take a whole user folder or system folder
            let safety = crate::safety::Rules::for_os(env.os, env.home.as_deref());
            for p in rules.pats.iter().filter(|p| !p.deny && p.comps.iter().all(|c| matches!(c, Comp::Name { literal: true, .. }))) {
                let path: Vec<String> = p.comps.iter().map(|c| if let Comp::Name { pat, .. } = c { String::from_utf8_lossy(pat).into_owned() } else { unreachable!() }).collect();
                let path = if env.os == Os::Windows { format!("{}\\{}", path[0], path[1..].join("\\")) } else { format!("/{}", path.join("/")) };
                assert!(!safety.check(&path).is_forbidden(), "{path} ({})", rules.rules[p.rule as usize].name);
            }
        }
    }
}

#[cfg(test)]
mod real {
    /// `SD_TEST_SCAN=<folder> cargo test --release cleanup::real -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn scan_a_real_folder() {
        let dir = std::env::var("SD_TEST_SCAN").expect("SD_TEST_SCAN");
        let h = crate::scan::local::start(dir.clone().into(), dir);
        while !h.progress.is_done() {
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        let t = h.tree.read().unwrap();
        let rules = super::Rules::builtin();
        let at = std::time::Instant::now();
        let m = rules.find(&t);
        let took = at.elapsed();
        let mut hits = m.hits.clone();
        hits.sort_by_key(|h| std::cmp::Reverse(t.get(h.node).size));
        let total: u64 = hits.iter().map(|h| t.get(h.node).size).sum();
        println!("{} nodes, {} hits, {} in {took:?}", t.nodes.len(), hits.len(), crate::tree::fmt_size(total));
        for h in hits.iter().take(40) {
            println!("{:>10} {:?} {:<22} {}", crate::tree::fmt_size(t.get(h.node).size), h.what, rules.rule(h.rule).name, t.path(h.node));
        }
    }
}
