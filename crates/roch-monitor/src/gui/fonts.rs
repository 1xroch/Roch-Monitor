//! The fonts installed on this machine, for the Settings window's font list (Roch GPU's `fonts.rs`).
//!
//! Windows records every installed font in the registry, the machine's under HKLM and the user's
//! own under HKCU, as "Name Style (TrueType)" mapped to a file. A family is offered when it has a
//! regular face; its bold face is used for headings when it has one.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// One family's faces.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Family {
    pub name: String,
    pub regular: PathBuf,
    pub bold: Option<PathBuf>,
    pub monospace: bool,
}

/// Families known to be fixed-pitch, listed first: the table's columns are laid out for one, and a
/// proportional face still works but looks less even.
const MONOSPACE: &[&str] = &[
    "Consolas",
    "Cascadia Mono",
    "Cascadia Code",
    "Courier New",
    "Lucida Console",
    "Lucida Sans Typewriter",
    "JetBrains Mono",
    "Fira Code",
    "Fira Mono",
    "Source Code Pro",
    "Hack",
    "DejaVu Sans Mono",
    "Roboto Mono",
    "Ubuntu Mono",
    "Inconsolata",
    "IBM Plex Mono",
    "Noto Sans Mono",
    "Liberation Mono",
    "SimSun-ExtB",
    "MS Gothic",
];

#[cfg(windows)]
pub const DEFAULT_FAMILY: &str = "Consolas";
#[cfg(windows)]
pub const DEFAULT_FONT_LABEL: &str = "Consolas (default)";
#[cfg(not(windows))]
pub const DEFAULT_FAMILY: &str = "Liberation Mono";
#[cfg(not(windows))]
pub const DEFAULT_FONT_LABEL: &str = "Liberation Mono (default)";

#[cfg(any(windows, test))]
const STYLE_WORDS: &[&str] = &[
    "Regular",
    "Bold",
    "Italic",
    "Oblique",
    "Light",
    "Semilight",
    "SemiLight",
    "Semibold",
    "SemiBold",
    "Medium",
    "Black",
    "Thin",
    "ExtraLight",
    "Extra Light",
    "ExtraBold",
    "Extra Bold",
    "Heavy",
    "Condensed",
    "Narrow",
];

/// "Consolas Bold (TrueType)" -> ("Consolas", "Bold").
#[cfg(any(windows, test))]
fn split_name(entry: &str) -> (String, String) {
    let base = entry.split(" (").next().unwrap_or(entry).trim();
    let mut family: Vec<&str> = base.split(' ').collect();
    let mut style: Vec<&str> = Vec::new();
    while let Some(last) = family.last() {
        if family.len() > 1 && STYLE_WORDS.iter().any(|w| w.eq_ignore_ascii_case(last)) {
            style.insert(0, family.pop().unwrap_or_default());
        } else {
            break;
        }
    }
    (family.join(" "), style.join(" "))
}

#[cfg(any(windows, test))]
fn font_path(value: &str, fonts_dir: &Path) -> PathBuf {
    let path = PathBuf::from(value);
    if path.is_absolute() { path } else { fonts_dir.join(path) }
}

fn is_font_file(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref(),
        Some("ttf") | Some("otf") | Some("ttc")
    )
}

/// `fixed` are the families the system itself says are fixed-pitch.
fn finish_families(
    regular: BTreeMap<String, PathBuf>,
    bold: BTreeMap<String, PathBuf>,
    fixed: &[String],
) -> Vec<Family> {
    let mut families: Vec<Family> = regular
        .into_iter()
        .map(|(name, path)| Family {
            monospace: MONOSPACE.iter().any(|m| m.eq_ignore_ascii_case(&name)) || fixed.contains(&name),
            bold: bold.get(&name).cloned(),
            regular: path,
            name,
        })
        .collect();
    families
        .sort_by(|a, b| b.monospace.cmp(&a.monospace).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    families
}

/// Group registry entries into families, fixed-pitch first. Pure, so it can be tested.
#[cfg(any(windows, test))]
pub fn families_from_entries(entries: &[(String, String)], fonts_dir: &Path) -> Vec<Family> {
    let mut regular: BTreeMap<String, PathBuf> = BTreeMap::new();
    let mut bold: BTreeMap<String, PathBuf> = BTreeMap::new();
    for (name, value) in entries {
        // Collections ("Cambria & Cambria Math") name several families in one file; the first is
        // the one the file opens as.
        let name = name.split(" & ").next().unwrap_or(name);
        let path = font_path(value, fonts_dir);
        if !is_font_file(&path) {
            continue;
        }
        let (family, style) = split_name(name);
        if family.is_empty() {
            continue;
        }
        match style.as_str() {
            "" | "Regular" => {
                regular.entry(family).or_insert(path);
            }
            "Bold" => {
                bold.entry(family).or_insert(path);
            }
            _ => {}
        }
    }
    finish_families(regular, bold, &[])
}

/// Group `fc-list --format=%{family[0]}\t%{style[0]}\t%{file}\t%{spacing}\t%{lang}\n` output into families without
/// stripping style words off family names like "Ubuntu Condensed" or "Roboto Medium".
#[cfg(any(not(windows), test))]
pub fn families_from_fc_list(output: &str) -> Vec<Family> {
    let mut regular: BTreeMap<String, PathBuf> = BTreeMap::new();
    let mut bold: BTreeMap<String, PathBuf> = BTreeMap::new();
    let mut fixed: Vec<String> = Vec::new();
    for line in output.lines() {
        let mut columns = line.split('\t');
        let (Some(family), Some(style), Some(path)) = (columns.next(), columns.next(), columns.next()) else {
            continue;
        };
        let family = family.trim();
        let path = PathBuf::from(path);
        if family.is_empty() || !is_font_file(&path) {
            continue;
        }
        // 100 is fontconfig's FC_MONO. Emoji and symbol fonts are fixed-pitch as well, and no use for text.
        if columns.next() == Some("100") && columns.next().is_some_and(|langs| langs.split('|').any(|l| l == "en")) {
            fixed.push(family.to_owned());
        }
        match style.trim() {
            "" | "Book" | "Regular" | "Normal" | "Roman" => {
                regular.entry(family.to_owned()).or_insert(path);
            }
            "Bold" => {
                bold.entry(family.to_owned()).or_insert(path);
            }
            _ => {}
        }
    }
    finish_families(regular, bold, &fixed)
}

#[cfg(windows)]
fn read_values(root: winreg::RegKey, fonts_dir: &Path) -> Vec<(String, String)> {
    let Ok(key) =
        root.open_subkey_with_flags(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Fonts", winreg::enums::KEY_READ)
    else {
        return Vec::new();
    };
    key.enum_values()
        .filter_map(Result::ok)
        .filter_map(|(name, _)| {
            let value: String = key.get_value(&name).ok()?;
            Some((name, font_path(&value, fonts_dir).to_string_lossy().into_owned()))
        })
        .collect()
}

#[cfg(windows)]
fn scan() -> Vec<Family> {
    let system_dir = PathBuf::from(std::env::var_os("WINDIR").unwrap_or_else(|| r"C:\Windows".into())).join("Fonts");
    let user_dir = PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_default()).join(r"Microsoft\Windows\Fonts");
    let mut entries = read_values(winreg::RegKey::predef(winreg::enums::HKEY_LOCAL_MACHINE), &system_dir);
    entries.extend(read_values(winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER), &user_dir));
    families_from_entries(&entries, &system_dir)
}

#[cfg(not(windows))]
fn scan() -> Vec<Family> {
    let Ok(output) = std::process::Command::new("fc-list")
        .arg("--format=%{family[0]}\t%{style[0]}\t%{file}\t%{spacing}\t%{lang}\n")
        .output()
    else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    families_from_fc_list(&String::from_utf8_lossy(&output.stdout))
}

/// Every installed family, read once: a font installed while the window is open shows on the next
/// start.
pub fn installed_families() -> &'static [Family] {
    static FAMILIES: OnceLock<Vec<Family>> = OnceLock::new();
    FAMILIES.get_or_init(scan)
}

pub fn find_family(name: &str) -> Option<&'static Family> {
    installed_families().iter().find(|f| f.name.eq_ignore_ascii_case(name) && f.regular.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_split_into_family_and_style() {
        assert_eq!(split_name("Consolas Bold (TrueType)"), ("Consolas".into(), "Bold".into()));
        assert_eq!(split_name("Cascadia Code SemiBold (TrueType)"), ("Cascadia Code".into(), "SemiBold".into()));
        assert_eq!(split_name("Arial (TrueType)"), ("Arial".into(), String::new()));
        assert_eq!(split_name("Black (TrueType)"), ("Black".into(), String::new()));
    }

    #[test]
    fn families_pair_regular_and_bold_and_put_monospace_first() {
        let dir = Path::new("C:\\Windows\\Fonts");
        let entries = vec![
            ("Arial (TrueType)".to_string(), "arial.ttf".to_string()),
            ("Consolas (TrueType)".to_string(), "consola.ttf".to_string()),
            ("Consolas Bold (TrueType)".to_string(), "consolab.ttf".to_string()),
            ("Consolas Italic (TrueType)".to_string(), "consolai.ttf".to_string()),
            ("Some Bitmap Font".to_string(), "font.fon".to_string()),
        ];
        let families = families_from_entries(&entries, dir);
        let names: Vec<&str> = families.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, vec!["Consolas", "Arial"]);
        assert_eq!(families[0].bold.as_deref(), Some(dir.join("consolab.ttf").as_path()));
        assert!(families[1].bold.is_none());
    }

    #[test]
    fn fc_list_keeps_families_ending_in_style_words() {
        let out = "\
Ubuntu Condensed\tRegular\t/usr/share/fonts/Ubuntu-C.ttf
Ubuntu Condensed\tBold\t/usr/share/fonts/Ubuntu-CB.ttf
Roboto Medium\tRegular\t/usr/share/fonts/Roboto-Medium.ttf
Liberation Mono\tRegular\t/usr/share/fonts/LiberationMono-Regular.ttf
Liberation Mono\tBold\t/usr/share/fonts/LiberationMono-Bold.ttf
Adwaita Mono\tRegular\t/usr/share/fonts/AdwaitaMono-Regular.ttf\t100\taa|en|fr
Noto Color Emoji\tRegular\t/usr/share/fonts/NotoColorEmoji.ttf\t100\tund-zsye
";
        let families = families_from_fc_list(out);
        let names: Vec<&str> = families.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(
            names,
            vec!["Adwaita Mono", "Liberation Mono", "Noto Color Emoji", "Roboto Medium", "Ubuntu Condensed"]
        );
        assert!(families[0].monospace && !families[2].monospace);
        assert!(families[1].monospace && families[1].bold.is_some());
        assert!(families[4].bold.is_some());
    }

    #[cfg(windows)]
    #[test]
    fn this_machine_has_consolas() {
        assert!(installed_families().iter().any(|f| f.name == "Consolas" && f.monospace));
    }
}
