//! Picking a game: the settings file (~/.gs2/config.json, which says where your games
//! are), `gs2 romdir`, and the little menu plain `gs2` shows. (Part of the gs2 command, not
//! the library.)

use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

/// The kinds of files that are PS2 games GS2 can read (disc images with 2048-byte sectors).
const GAME_EXTENSIONS: &[&str] = &["iso"];

/// Where games are when the settings file doesn't say.
fn default_rom_dir() -> PathBuf {
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).unwrap_or_else(|| ".".into());
    PathBuf::from(home).join("Games").join("PS2")
}

fn config_path() -> PathBuf {
    // ~/.gs2, next to bios/ and memcards/
    gs2::bios::bios_dir().parent().map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from(".gs2")).join("config.json")
}

/// GS2's settings. (Just one so far.)
pub struct Config {
    pub rom_dir: PathBuf,
}

impl Config {
    /// Read ~/.gs2/config.json (anything missing or broken gets the default).
    pub fn load() -> Config {
        let text = std::fs::read_to_string(config_path()).unwrap_or_default();
        let rom_dir = json_string(&text, "rom_dir").map(PathBuf::from).unwrap_or_else(default_rom_dir);
        Config { rom_dir }
    }

    pub fn save(&self) -> std::io::Result<()> {
        let path = config_path();
        if let Some(dir) = path.parent() { std::fs::create_dir_all(dir)?; }
        let text = format!("{{\n  \"rom_dir\": \"{}\"\n}}\n", json_escape(&self.rom_dir.to_string_lossy()));
        std::fs::write(path, text)
    }
}

/// Find `"key": "value"` in a JSON file and return the value. (A whole JSON reader would
/// be overkill for one setting.)
fn json_string(text: &str, key: &str) -> Option<String> {
    let at = text.find(&format!("\"{key}\""))? + key.len() + 2;
    let rest = text[at..].trim_start().strip_prefix(':')?.trim_start().strip_prefix('"')?;
    let mut out = String::new();
    let mut chars = rest.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some(out),
            '\\' => match chars.next()? {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                'u' => {
                    let hex: String = chars.by_ref().take(4).collect();
                    out.push(char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?);
                }
                other => out.push(other), // \\ \" \/
            },
            c => out.push(c),
        }
    }
    None
}

fn json_escape(s: &str) -> String {
    s.chars().flat_map(|c| match c {
        '"' => vec!['\\', '"'],
        '\\' => vec!['\\', '\\'],
        '\n' => vec!['\\', 'n'],
        c => vec![c],
    }).collect()
}

/// `gs2 romdir` shows where GS2 looks for games; `gs2 romdir <folder>` changes it.
pub fn romdir_command(args: &[String]) {
    let mut config = Config::load();
    match args.first() {
        None => {
            println!("{}", config.rom_dir.display());
            if !config.rom_dir.is_dir() { println!("(that folder doesn't exist yet)"); }
        }
        Some(dir) => {
            let dir = PathBuf::from(dir);
            let dir = std::fs::canonicalize(&dir).map(strip_verbatim).unwrap_or(dir);
            if !dir.is_dir() { eprintln!("[gs2] warning: {} isn't a folder (saved anyway)", dir.display()); }
            config.rom_dir = dir;
            match config.save() {
                Ok(()) => println!("[gs2] games folder is now {}", config.rom_dir.display()),
                Err(e) => { eprintln!("couldn't save {}: {e}", config_path().display()); std::process::exit(1); }
            }
        }
    }
}

/// Windows' "canonical" paths start with \\?\, which looks scary: take it off.
fn strip_verbatim(p: PathBuf) -> PathBuf {
    match p.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
        Some(rest) => PathBuf::from(rest),
        None => p,
    }
}

/// Every PS2 disc image in `dir` (and folders inside it, two levels deep), sorted by name.
pub fn find_games(dir: &Path) -> Vec<PathBuf> {
    fn walk(dir: &Path, depth: u32, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        for e in entries.flatten() {
            let path = e.path();
            if path.is_dir() {
                if depth < 2 { walk(&path, depth + 1, out); }
            } else if path.extension().and_then(|x| x.to_str())
                .is_some_and(|x| GAME_EXTENSIONS.contains(&x.to_ascii_lowercase().as_str())) {
                out.push(path);
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, 0, &mut out);
    out.sort_by_key(|p| name_of(p).to_lowercase());
    out
}

/// The games whose name has `filter` in it (any upper/lower case).
pub fn filter_games<'a>(games: &'a [PathBuf], filter: &str) -> Vec<&'a PathBuf> {
    let filter = filter.to_lowercase();
    games.iter().filter(|g| name_of(g).to_lowercase().contains(&filter)).collect()
}

/// The menu: list the games, and let the player type a number (or part of a name to
/// narrow the list down). None = they didn't pick one.
pub fn pick_game() -> Option<PathBuf> {
    let config = Config::load();
    let games = find_games(&config.rom_dir);
    if games.is_empty() {
        eprintln!("[gs2] no games (.iso disc images) in {}", config.rom_dir.display());
        eprintln!("      put some there, or point GS2 at your games folder:  gs2 romdir <folder>");
        return None;
    }
    choose(&games, &mut std::io::stdin().lock(), &mut std::io::stdout())
}

/// The menu itself, reading answers from `input` (the keyboard, or a test's text).
fn choose(games: &[PathBuf], input: &mut dyn BufRead, out: &mut dyn Write) -> Option<PathBuf> {
    let mut filter = String::new();
    loop {
        let shown = filter_games(games, &filter);
        writeln!(out).ok();
        if shown.is_empty() { writeln!(out, "  (no games have \"{filter}\" in their name)").ok(); }
        for (i, g) in shown.iter().enumerate() { writeln!(out, "  {:3}  {}", i + 1, name_of(g)).ok(); }
        write!(out, "\nwhich game? type its number, or part of its name to search (Enter on its own quits): ").ok();
        out.flush().ok();
        let mut line = String::new();
        if input.read_line(&mut line).ok()? == 0 { return None; } // no keyboard (end of input)
        let line = line.trim();
        if line.is_empty() { return None; }
        if let Ok(n) = line.parse::<usize>() {
            if let Some(g) = n.checked_sub(1).and_then(|i| shown.get(i)) { return Some((*g).clone()); }
            // not a number on the list, but maybe part of a name ("2002")
            if filter_games(games, line).is_empty() {
                writeln!(out, "  there's no game number {n}").ok();
                continue;
            }
        }
        filter = line.to_string();
    }
}

fn name_of(p: &Path) -> String {
    p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_and_writes_the_setting() {
        let text = format!("{{\n  \"rom_dir\": \"{}\"\n}}\n", json_escape(r#"C:\Games\PS2 "best""#));
        assert_eq!(json_string(&text, "rom_dir").as_deref(), Some(r#"C:\Games\PS2 "best""#));
        assert_eq!(json_string(r#"{"rom_dir" : "a\u0041b"}"#, "rom_dir").as_deref(), Some("aAb"));
        assert_eq!(json_string("{}", "rom_dir"), None);
    }

    #[test]
    fn finds_filters_and_picks_games_in_a_folder() {
        let dir = std::env::temp_dir().join(format!("gs2-picker-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("GTA/Vice City")).unwrap();
        std::fs::create_dir_all(dir.join("a/b/c")).unwrap();
        for f in ["Grand Theft Auto III (USA).iso", "readme.txt", "GTA III.bin", "GTA/Vice City/Grand Theft Auto - Vice City (USA).ISO",
                  "GTA/Grand Theft Auto - San Andreas (USA).iso", "a/b/c/Too Deep.iso"] {
            std::fs::write(dir.join(f), b"").unwrap();
        }
        let games = find_games(&dir);
        let names: Vec<String> = games.iter().map(|p| name_of(p)).collect();
        assert_eq!(names, ["Grand Theft Auto - San Andreas (USA)", "Grand Theft Auto - Vice City (USA)", "Grand Theft Auto III (USA)"]);

        let names = |v: Vec<&PathBuf>| v.iter().map(|p| name_of(p)).collect::<Vec<_>>();
        assert_eq!(names(filter_games(&games, "VICE")), ["Grand Theft Auto - Vice City (USA)"]);
        assert_eq!(names(filter_games(&games, " - ")), ["Grand Theft Auto - San Andreas (USA)", "Grand Theft Auto - Vice City (USA)"]);
        assert!(filter_games(&games, "zelda").is_empty());

        // type part of a name, then a number from the shorter list
        let got = choose(&games, &mut "auto -\n2\n".as_bytes(), &mut Vec::new()).unwrap();
        assert_eq!(name_of(&got), "Grand Theft Auto - Vice City (USA)");
        assert_eq!(choose(&games, &mut "iii\n1\n".as_bytes(), &mut Vec::new()).map(|g| name_of(&g)).as_deref(), Some("Grand Theft Auto III (USA)"));
        // a number that isn't there, then a good one
        let mut out = Vec::new();
        assert_eq!(choose(&games, &mut "9\n1\n".as_bytes(), &mut out).map(|g| name_of(&g)).as_deref(), Some("Grand Theft Auto - San Andreas (USA)"));
        assert!(String::from_utf8_lossy(&out).contains("there's no game number 9"));
        // Enter on its own, or no keyboard at all, picks nothing
        assert_eq!(choose(&games, &mut "\n".as_bytes(), &mut Vec::new()), None);
        assert_eq!(choose(&games, &mut "".as_bytes(), &mut Vec::new()), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
