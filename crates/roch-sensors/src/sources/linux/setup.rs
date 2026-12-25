//! `rochmonitor setup`: stop asking for the password for the readings only root can take.
//!
//! Those are the board's own sensors (`board_voltages`), which without setup start their root helper
//! through `pkexec` when **Voltages → Read board sensors** is chosen, with a password each time, and an
//! NVIDIA card's hot spot and memory chip temperatures (`gpu_registers`), which without it are not
//! read. Setup writes a polkit rule that lets the person who ran it start exactly one program, with
//! exactly either helper argument, from their own active session, without a password. The program has to be one nobody but root can change, or the rule
//! would hand out root:
//!
//! * installed by a package (`/usr/bin/rochmonitor`): it already is, so the rule names it, and an
//!   update that replaces it in place keeps working with no setup to repeat;
//! * anywhere else (`~/.local/bin`, where anything running as you could replace it): setup copies
//!   it to [`INSTALLED`], root-owned, and the rule names the copy. The window uses the copy only
//!   while it is this same build, so after an update it asks again until setup is run again.
//!
//! The rules folder is readable only by root, so setup also leaves a [`RECORD_FILE`] anyone can read,
//! saying which program the rule names and for whom. With it a monitor knows that a helper will start
//! without a prompt, and starts it by itself.
//!
//! The trade: anything running as you can then start the helpers silently and do what they allow,
//! which is reading the board's Super I/O inputs through the ISA ports and the card's temperature
//! registers. They write no setting.
//!
//! `rochmonitor setup --cpu-power` is separate, and needs no helper: the kernel publishes the
//! processor's energy counter in a file only root can open, and this hands that one file to the
//! person who ran it, now and at every boot. It is asked for by name because the kernel closed the
//! file on purpose (CVE-2020-8694): how the power moves tells anything that can read it something
//! about what other programs are computing.

use std::ffi::CStr;
use std::io::Write;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt, fchown};
use std::path::{Path, PathBuf};

use super::{board_voltages, gpu_registers};

/// The root-owned copy setup installs for a program that is not already root-owned.
pub const INSTALLED: &str = "/usr/local/bin/rochmonitor";
/// The polkit rule that lets its owner start the helper without a password.
pub const RULE_FILE: &str = "/etc/polkit-1/rules.d/49-rochmonitor.rules";
/// What the rule names, where anyone can read it.
const RECORD_FILE: &str = "/etc/rochmonitor-setup";

/// The udev rule that hands the energy counters to one user, at every boot.
const POWER_RULE_FILE: &str = "/etc/udev/rules.d/60-rochmonitor-cpu-power.rules";
const POWERCAP: &str = "/sys/class/powercap";

const USAGE: &str = "\
rochmonitor setup              let you read the board's sensors and an NVIDIA card's hot spot and memory
                               chip temperatures without a password (run it with sudo)
rochmonitor setup --cpu-power  let you read the processor's power, which the kernel keeps to root (with sudo)
rochmonitor setup --status     say what is set up, and whether this build will use it
rochmonitor setup --show       what setup would change, without changing it
rochmonitor setup --undo       remove all of it (with sudo)
";

/// The command that runs setup with `flags` from here. sudo searches its own short path, which leaves
/// out ~/.local/bin and finds an older copy in /usr/local/bin first, so the program is named in full
/// unless it is the one sudo would find.
pub fn command(flags: &str) -> String {
    let exe = exe_text();
    let program = if exe == "/usr/bin/rochmonitor" && !Path::new(INSTALLED).exists() { "rochmonitor" } else { &exe };
    if program.contains(' ') {
        format!("sudo '{program}' setup{flags}")
    } else {
        format!("sudo {program} setup{flags}")
    }
}

/// The program to hand `pkexec`: this one when nobody but root can change it (a package install),
/// else the installed copy while it is this very build, else this executable, which brings the
/// password prompt back rather than run an older helper.
pub fn helper_program() -> std::io::Result<PathBuf> {
    let exe = std::env::current_exe()?;
    Ok(if root_protected(&exe) || !installed_matches(&exe) { exe } else { PathBuf::from(INSTALLED) })
}

/// The record for the program and the user a rule names.
fn record_text(program: &str, uid: u32) -> String {
    format!(
        "# Written by `rochmonitor setup`: the program {RULE_FILE} lets a user start, and the user's number.\n\
         {uid} {program}\n"
    )
}

/// The program a record says `uid` may start.
fn recorded(record: &str, uid: u32) -> Option<&str> {
    let (user, program) = record.lines().find(|line| !line.starts_with('#'))?.split_once(' ')?;
    (user.parse() == Ok(uid)).then_some(program)
}

/// Whether a helper starts without a password prompt: setup was run for this user, and by the build
/// that would be started.
pub fn helper_ready() -> bool {
    let Ok(record) = std::fs::read_to_string(RECORD_FILE) else { return false };
    // SAFETY: getuid only returns the caller's user ID.
    let uid = unsafe { libc::getuid() };
    recorded(&record, uid).is_some_and(|program| helper_program().is_ok_and(|p| p == Path::new(program)))
}

/// Root-owned and writable by nobody else: the file, and every folder above it, since whoever can
/// write a folder can swap the file inside it.
fn root_protected(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|meta| meta.is_file() && root_only(&meta)) && folders_protected(path)
}

fn root_only(meta: &std::fs::Metadata) -> bool {
    meta.uid() == 0 && meta.mode() & 0o022 == 0
}

/// Every folder above `path` root-owned and writable by nobody else: whether a file put there
/// would stay the one put there.
fn folders_protected(path: &Path) -> bool {
    path.ancestors()
        .skip(1)
        .all(|folder| folder.as_os_str().is_empty() || std::fs::metadata(folder).is_ok_and(|meta| root_only(&meta)))
}

/// The copy is root-owned, in folders nobody else can write either, and byte for byte the running
/// program. The folders matter as much as the file: on a Debian whose /usr/local/bin is still the
/// old root:staff 2775, anyone in staff could swap the copy for something the rule runs as root.
fn installed_matches(exe: &Path) -> bool {
    let installed = Path::new(INSTALLED);
    if !root_protected(installed) {
        return false;
    }
    if same_file(exe, installed) {
        return true;
    }
    let Ok(meta) = std::fs::metadata(installed) else {
        return false;
    };
    let Ok(own) = std::fs::metadata(exe) else {
        return false;
    };
    own.len() == meta.len() && matches!((std::fs::read(exe), std::fs::read(installed)), (Ok(a), Ok(b)) if a == b)
}

pub fn run(arguments: &[String]) -> i32 {
    match arguments.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        [] => install(),
        ["--cpu-power"] => install_power(),
        ["--status"] => status(),
        ["--show"] => show(),
        ["--undo"] => undo(),
        _ => {
            eprint!("{USAGE}");
            2
        }
    }
}

fn exe_text() -> String {
    std::env::current_exe().map(|e| e.display().to_string()).unwrap_or_else(|_| "rochmonitor".into())
}

fn require_root(verb: &str) -> bool {
    if crate::hw::is_elevated() {
        return true;
    }
    // sudo searches only its own short path, which a home install is not on.
    eprintln!("That needs root. Run: sudo {} setup{verb}", exe_text());
    false
}

/// Who asked: the user behind sudo or pkexec. Never root, by either route: a rule for root lets
/// nothing new, and `pkexec rochmonitor setup` from a root shell is root running it directly.
fn invoking_user() -> Option<String> {
    if let Ok(name) = std::env::var("SUDO_USER")
        && !name.is_empty()
        && name != "root"
    {
        return Some(name);
    }
    let uid: u32 = std::env::var("PKEXEC_UID").ok()?.parse().ok()?;
    if uid == 0 {
        return None;
    }
    // SAFETY: getpwuid returns static storage or null; the name is copied out before anything
    // else here could call it again.
    unsafe {
        let entry = libc::getpwuid(uid);
        (!entry.is_null()).then(|| CStr::from_ptr((*entry).pw_name).to_string_lossy().into_owned())
    }
}

/// A user name as polkit sees it, checked so it can go into the rule as a plain string.
fn plain_name(name: &str) -> bool {
    !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

/// A path as it can go into the rule as a plain string.
fn plain_path(path: &str) -> bool {
    path.starts_with('/') && !path.bytes().any(|b| b == b'"' || b == b'\\' || b.is_ascii_control())
}

fn rule_text(user: &str, program: &str) -> String {
    format!(
        "// Written by `rochmonitor setup` for {user}; `sudo rochmonitor setup --undo` removes it.\n\
         // Lets {user} start Roch Monitor's sensor helpers without a password: only {program}, which nobody\n\
         // but root can change, only with these two arguments, and only from an active local session.\n\
         polkit.addRule(function (action, subject) {{\n\
         \x20   if (action.id == \"org.freedesktop.policykit.exec\" &&\n\
         \x20       action.lookup(\"program\") == \"{program}\" &&\n\
         \x20       (action.lookup(\"command_line\") == \"{program} {board}\" ||\n\
         \x20        action.lookup(\"command_line\") == \"{program} {gpu}\") &&\n\
         \x20       subject.user == \"{user}\" && subject.local && subject.active) {{\n\
         \x20       return polkit.Result.YES;\n\
         \x20   }}\n\
         }});\n",
        board = board_voltages::HELPER_ARG,
        gpu = gpu_registers::HELPER_ARG,
    )
}

/// `*:*:*` are the zones inside a package, whose energy this never reads.
fn power_rule_text(user: &str) -> String {
    format!(
        "# Written by `rochmonitor setup --cpu-power`. Lets {user} read the processor's energy counters, which the\n\
         # kernel keeps to root, so Roch Monitor can show the package power. Nothing can be written through them.\n\
         # Delete this file, or run `sudo rochmonitor setup --undo`, to take that back.\n\
         ACTION==\"add|change\", SUBSYSTEM==\"powercap\", KERNEL==\"*rapl*:*\", KERNEL!=\"*:*:*\", \
         RUN+=\"/bin/sh -c '[ ! -f /sys%p/energy_uj ] || /bin/chown {user} /sys%p/energy_uj'\"\n"
    )
}

/// Every package's energy counter under `root`.
fn energy_counters(root: &Path) -> Vec<PathBuf> {
    super::paths(root)
        .into_iter()
        .filter(|zone| {
            zone.file_name()
                .and_then(|n| n.to_str())
                .and_then(|n| n.split_once(':'))
                .is_some_and(|(kind, index)| kind.contains("rapl") && index.parse::<u32>().is_ok())
        })
        .map(|zone| zone.join("energy_uj"))
        .filter(|counter| counter.is_file())
        .collect()
}

fn uid_of(user: &str) -> Option<u32> {
    let name = std::ffi::CString::new(user).ok()?;
    // SAFETY: getpwnam returns static storage or null; the number is copied out before anything else
    // here could call it again.
    unsafe {
        let entry = libc::getpwnam(name.as_ptr());
        (!entry.is_null()).then(|| (*entry).pw_uid)
    }
}

fn install_power() -> i32 {
    if !require_root(" --cpu-power") {
        return 1;
    }
    let Some((user, uid)) =
        invoking_user().filter(|u| plain_name(u)).and_then(|u| Some((uid_of(&u)?, u))).map(|(i, u)| (u, i))
    else {
        eprintln!("Could not tell who this is for: run it through sudo or pkexec rather than as root directly.");
        return 1;
    };
    let counters = energy_counters(Path::new(POWERCAP));
    if counters.is_empty() {
        eprintln!("This kernel publishes no package energy counter under {POWERCAP}, so there is nothing to set up.");
        return 1;
    }
    if let Err(error) = put(Path::new(POWER_RULE_FILE), power_rule_text(&user).as_bytes(), 0o644) {
        eprintln!("Setup failed: {error}");
        return 1;
    }
    // The rule covers the next boot; this covers now.
    for counter in &counters {
        if let Err(error) = std::os::unix::fs::chown(counter, Some(uid), None) {
            eprintln!("{}: {error}", counter.display());
            return 1;
        }
    }
    println!("Wrote {POWER_RULE_FILE}: {user} can now read the processor's energy counters.");
    println!("Anything running as {user} can read them too. Restart Roch Monitor to see the package power.");
    println!("`{}` removes it.", command(" --undo"));
    0
}

fn show() -> i32 {
    println!("Setup would:");
    match std::env::current_exe() {
        Ok(exe) if root_protected(&exe) => {
            println!("  leave this program where it is: {} is root-owned, so the rule can name it", exe.display())
        }
        _ => println!("  copy this program to {INSTALLED}, owned by root and writable only by root"),
    }
    println!("  write {RULE_FILE}, letting you start that program as one of its two helpers without a password:");
    println!("    {} reads the board's sensors", board_voltages::HELPER_ARG);
    println!("    {} reads an NVIDIA card's hot spot and memory chips", gpu_registers::HELPER_ARG);
    println!("  write {RECORD_FILE}, which says so where you can read it");
    println!("Anything running as you could then take those readings without asking; they change no setting.");
    println!("Setup --cpu-power would:");
    println!("  write {POWER_RULE_FILE}, giving you the energy counters under {POWERCAP}, now and at every boot");
    println!("Anything running as you could then read the processor's power; nothing can be written through it.");
    0
}

fn install() -> i32 {
    if !require_root("") {
        return 1;
    }
    let Some((user, uid)) = invoking_user().filter(|u| plain_name(u)).and_then(|u| uid_of(&u).map(|uid| (u, uid)))
    else {
        eprintln!("Could not tell who this is for: run it through sudo or pkexec rather than as root directly.");
        return 1;
    };
    match install_files(&user, uid) {
        Ok((program, copied)) => {
            println!("Wrote {RULE_FILE}. Reading the board's sensors will no longer ask {user} for a password,");
            println!("and Roch Monitor now starts with them, and with an NVIDIA card's hot spot and memory chips.");
            if copied {
                println!(
                    "It names the copy at {program}: after updating Roch Monitor, run setup again from the new build by its full path (for a home install, `sudo ~/.local/bin/rochmonitor setup`), since a bare `sudo rochmonitor` finds this copy first."
                );
            } else {
                println!("It names {program}, so an update installed in its place keeps working.");
            }
            let exe = std::env::current_exe().unwrap_or_default();
            if let Some(note) = stale_copy_note(same_file(&exe, Path::new(INSTALLED)), home_build(&user).as_deref()) {
                println!("{note}");
            }
            println!("`{}` removes it.", command(" --undo"));
            0
        }
        Err(error) => {
            eprintln!("Setup failed: {error}");
            1
        }
    }
}

/// Creates `path` for writing, failing rather than following anything already there. As root, in
/// a folder someone else might also write, a plain create would write through a symlink planted at
/// the temporary name to whatever it points at; O_EXCL refuses any existing name, a dangling
/// symlink included, and O_NOFOLLOW says so again.
fn create_exclusive(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).custom_flags(libc::O_NOFOLLOW).open(path)
}

/// Writes `bytes` to `target` through a temporary name in the same folder, root-owned with
/// `mode`, so what is there is always whole. The owner and mode are set on the open file, not on
/// the name, and nothing is written until the file is known to be a new one of ours.
fn put(target: &Path, bytes: &[u8], mode: u32) -> Result<(), String> {
    let folder = target.parent().ok_or("no folder")?;
    std::fs::create_dir_all(folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    let name = target.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let temporary = folder.join(format!(".{name}.new"));
    // A leftover from an interrupted run; a symlink there goes, not what it points at.
    let _ = std::fs::remove_file(&temporary);
    let mut created = false;
    let result = (|| {
        let mut file = create_exclusive(&temporary).map_err(|e| format!("{}: {e}", temporary.display()))?;
        created = true;
        fchown(&file, Some(0), Some(0)).map_err(|e| format!("chown: {e}"))?;
        file.set_permissions(std::fs::Permissions::from_mode(mode)).map_err(|e| format!("chmod: {e}"))?;
        file.write_all(bytes).and_then(|()| file.sync_all()).map_err(|e| format!("{}: {e}", temporary.display()))?;
        std::fs::rename(&temporary, target).map_err(|e| format!("{}: {e}", target.display()))
    })();
    // Only a file this run created is cleaned up: one already there when the create failed is not.
    if result.is_err() && created {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}

/// What setup does with the program it was run as.
#[derive(Debug, PartialEq, Eq)]
enum Plan {
    /// Name it where it is: a package's root-owned program, or the copy an earlier setup made,
    /// being run again (`sudo rochmonitor setup` finds /usr/local/bin first on sudo's own path).
    /// `remove_copy`: an earlier copy is now stale and goes, which is never the program itself.
    InPlace { remove_copy: bool },
    /// Copy it to [`INSTALLED`] and name the copy.
    Copy,
}

/// `protected`: the program is root-protected; `is_copy`: it is the very file at [`INSTALLED`].
fn plan(protected: bool, is_copy: bool) -> Plan {
    if protected { Plan::InPlace { remove_copy: !is_copy } } else { Plan::Copy }
}

/// The same file, by device and inode: `current_exe` resolves symlinks, so the running program can
/// be [`INSTALLED`] under another name when a folder on the way is a symlink.
fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::metadata(a), std::fs::metadata(b)) {
        (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
        _ => false,
    }
}

/// `user`'s home install, the one `install.sh` puts at ~/.local/bin/rochmonitor, when there is
/// one and it is not byte for byte the copy at [`INSTALLED`].
fn home_build(user: &str) -> Option<PathBuf> {
    let name = std::ffi::CString::new(user).ok()?;
    // SAFETY: getpwnam returns static storage or null; the folder is copied out before anything
    // else here could call it again.
    let home = unsafe {
        let entry = libc::getpwnam(name.as_ptr());
        if entry.is_null() {
            return None;
        }
        PathBuf::from(CStr::from_ptr((*entry).pw_dir).to_string_lossy().into_owned())
    };
    let build = home.join(".local/bin/rochmonitor");
    let differs = match (std::fs::read(&build), std::fs::read(INSTALLED)) {
        (Ok(a), Ok(b)) => a != b,
        _ => false,
    };
    differs.then_some(build)
}

/// What to tell someone who ran setup as the copy it made earlier (`sudo rochmonitor setup` finds
/// /usr/local/bin before ~/.local/bin) while a different build is installed in their home: the rule
/// now names the old copy, and the new build will keep asking until setup is run from it.
fn stale_copy_note(run_as_copy: bool, home_build: Option<&Path>) -> Option<String> {
    let build = home_build.filter(|_| run_as_copy)?;
    Some(format!(
        "This ran as the copy at {INSTALLED}, which differs from {}: run `sudo {} setup` so the rule names that build.",
        build.display(),
        build.display()
    ))
}

/// Take back what an earlier setup left for the copy: the copy itself, and the rule, when it names
/// the copy or cannot be read to tell. Called when the copy can no longer be trusted, since a rule
/// naming a file others can replace hands out root without a password whether or not the copy is
/// there, and removing a file is atomic.
fn withdraw_copy() {
    let _ = std::fs::remove_file(INSTALLED);
    let _ = std::fs::remove_file(RECORD_FILE);
    match std::fs::read_to_string(RULE_FILE) {
        Ok(rule) if !rule_names_copy(&rule) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        _ => {
            let _ = std::fs::remove_file(RULE_FILE);
        }
    }
}

/// Whether a rule's text names the copy at [`INSTALLED`] as its program.
fn rule_names_copy(rule: &str) -> bool {
    rule.contains(&format!("\"{INSTALLED}\""))
}

/// The program the rule names, and whether it is setup's own copy (to be redone after an update).
fn install_files(user: &str, uid: u32) -> Result<(String, bool), String> {
    let exe = std::env::current_exe().map_err(|e| format!("could not find this program: {e}"))?;
    let (program, copied) = match plan(root_protected(&exe), same_file(&exe, Path::new(INSTALLED))) {
        Plan::InPlace { remove_copy } => {
            // A package's program: a stale copy an earlier setup made would only confuse, so it
            // goes. Run as that copy, it is the program, and removing it would leave the rule
            // naming nothing.
            if remove_copy {
                let _ = std::fs::remove_file(INSTALLED);
            }
            (exe.display().to_string(), !remove_copy)
        }
        Plan::Copy => {
            // A root-owned file is not enough when a folder above it can be written by others
            // (Debian's old root:staff /usr/local/bin): the copy could be swapped and then run as
            // root without a password. Checked before anything is written, and again after, and on
            // refusal an earlier setup's copy and the rule naming it go too: that rule is the hole
            // whether or not the copy is still there.
            let refuse = || {
                withdraw_copy();
                format!(
                    "a folder above {INSTALLED} can be written by someone other than root, so a copy there could be replaced and run as root. Any earlier copy and the rule naming it are removed. Install Roch Monitor from a package, or make /usr/local/bin writable by root alone (sudo chmod g-w /usr/local/bin) and run setup again."
                )
            };
            if !folders_protected(Path::new(INSTALLED)) {
                return Err(refuse());
            }
            let bytes = std::fs::read(&exe).map_err(|e| format!("{}: {e}", exe.display()))?;
            put(Path::new(INSTALLED), &bytes, 0o755)?;
            if !root_protected(Path::new(INSTALLED)) {
                return Err(refuse());
            }
            (INSTALLED.to_string(), true)
        }
    };
    if !plain_path(&program) {
        return Err(format!("{program} cannot be named in a polkit rule"));
    }
    put(Path::new(RULE_FILE), rule_text(user, &program).as_bytes(), 0o644)?;
    // Last: it says the rule is there.
    put(Path::new(RECORD_FILE), record_text(&program, uid).as_bytes(), 0o644)?;
    Ok((program, copied))
}

fn power_status() {
    let counters = energy_counters(Path::new(POWERCAP));
    let readable = counters.iter().any(|c| std::fs::File::open(c).is_ok());
    println!(
        "CPU power: {}",
        if counters.is_empty() {
            format!("this kernel publishes no package energy counter under {POWERCAP}.")
        } else if readable && !crate::hw::is_elevated() {
            "set up; you can read the energy counters.".to_owned()
        } else if Path::new(POWER_RULE_FILE).exists() {
            format!("set up: {POWER_RULE_FILE} is in place.")
        } else {
            format!("not set up; only root can read the energy counters. Run `{}`.", command(" --cpu-power"))
        }
    );
}

fn status() -> i32 {
    power_status();
    board_status()
}

fn board_status() -> i32 {
    // As root through sudo, whoever ran that is the one being asked about.
    // SAFETY: getuid only returns the caller's user ID.
    let uid = invoking_user().and_then(|user| uid_of(&user)).unwrap_or_else(|| unsafe { libc::getuid() });
    // The rules folder is readable only by root and polkit, so as yourself the rule cannot be seen.
    let rule = match std::fs::metadata(RULE_FILE) {
        Ok(_) => Some(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(false),
        Err(_) => None,
    };
    let record = std::fs::read_to_string(RECORD_FILE).ok();
    let program = helper_program().unwrap_or_default();
    println!(
        "Board sensors, and an NVIDIA card's hot spot and memory chips: {}",
        state(record.as_deref(), rule, uid, &program)
    );
    0
}

/// What `--status` says for `uid`, whose helper would be `program`. `rule` is whether the polkit rule is
/// there, `None` where that cannot be seen; the record is written with it and says what it names.
fn state(record: Option<&str>, rule: Option<bool>, uid: u32, program: &Path) -> String {
    let again = command("");
    let Some(record) = record else {
        return if rule == Some(true) {
            format!("set up by an earlier version. Run `{again}` once more so this one uses it.")
        } else {
            format!("not set up, so the board's sensors ask for a password each time. Run `{again}`.")
        };
    };
    if rule == Some(false) {
        return format!("partly set up: {RULE_FILE} is missing. Run `{again}` again.");
    }
    match recorded(record, uid) {
        None => format!("set up for another user. `{again}` sets them up for you instead."),
        Some(named) if Path::new(named) != program => {
            format!("set up for {named}, which this build differs from, so it asks. Run `{again}` to update it.")
        }
        Some(named) => format!("set up; {named} reads them without a password."),
    }
}

fn undo() -> i32 {
    if !require_root(" --undo") {
        return 1;
    }
    let mut failed = false;
    if Path::new(POWER_RULE_FILE).exists() {
        for counter in energy_counters(Path::new(POWERCAP)) {
            if let Err(e) = std::os::unix::fs::chown(&counter, Some(0), None) {
                eprintln!("{}: {e}", counter.display());
                failed = true;
            }
        }
    }
    for path in [RECORD_FILE, RULE_FILE, INSTALLED, POWER_RULE_FILE] {
        match std::fs::remove_file(path) {
            Ok(()) => println!("Removed {path}"),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                eprintln!("{path}: {e}");
                failed = true;
            }
        }
    }
    i32::from(failed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_status_follows_the_record_and_the_rule() {
        let program = Path::new(INSTALLED);
        let record = record_text(INSTALLED, 1000);
        // As yourself, the rule cannot be seen.
        assert!(state(Some(&record), None, 1000, program).starts_with("set up; "));
        assert!(state(Some(&record), Some(true), 1000, program).starts_with("set up; "));
        assert!(state(Some(&record), Some(false), 1000, program).starts_with("partly set up"));
        assert!(state(Some(&record), None, 1001, program).starts_with("set up for another user"));
        assert!(state(Some(&record), None, 1000, Path::new("/home/a/rochmonitor")).contains("differs"));
        assert!(state(None, None, 1000, program).starts_with("not set up"));
        assert!(state(None, Some(true), 1000, program).starts_with("set up by an earlier version"));
    }

    #[test]
    fn the_rule_names_only_one_program_for_one_user() {
        let rule = rule_text("local", "/usr/bin/rochmonitor");
        for argument in ["--board-voltage-helper", "--gpu-temperature-helper"] {
            assert!(rule.contains(&format!("action.lookup(\"command_line\") == \"/usr/bin/rochmonitor {argument}\"")));
        }
        assert_eq!(rule.matches("command_line").count(), 2);
        assert!(rule.contains("action.lookup(\"program\") == \"/usr/bin/rochmonitor\""));
        assert!(rule.contains("subject.user == \"local\" && subject.local && subject.active"));
        assert!(!rule.contains(".local/bin"));
    }

    #[test]
    fn the_record_is_only_for_the_user_it_names() {
        let record = record_text(INSTALLED, 1000);
        assert_eq!(recorded(&record, 1000), Some(INSTALLED));
        assert_eq!(recorded(&record, 1001), None);
        for not_one in ["", "# only a comment\n", "1000\n", "x /usr/bin/rochmonitor\n"] {
            assert_eq!(recorded(not_one, 1000), None, "{not_one:?}");
        }
    }

    #[test]
    fn the_power_rule_gives_one_user_the_package_counters_only() {
        let rule = power_rule_text("local");
        let live: Vec<&str> = rule.lines().filter(|l| !l.starts_with('#')).collect();
        assert_eq!(live.len(), 1, "udev reads one rule a line:\n{rule}");
        assert!(live[0].contains("SUBSYSTEM==\"powercap\"") && live[0].contains("KERNEL!=\"*:*:*\""));
        assert!(live[0].contains("/bin/chown local /sys%p/energy_uj"));
        assert!(!rule.contains("chmod"), "the file's mode stays the kernel's");
    }

    #[test]
    fn the_counters_are_the_packages_not_the_zones_inside_them() {
        let dir = std::env::temp_dir().join(format!("rochmonitor-powercap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for zone in ["intel-rapl", "intel-rapl:0", "intel-rapl:0:0", "intel-rapl-mmio:0", "dtpm:0"] {
            std::fs::create_dir_all(dir.join(zone)).unwrap();
            if zone != "intel-rapl" {
                std::fs::write(dir.join(zone).join("energy_uj"), "1\n").unwrap();
            }
        }
        let found: Vec<_> = energy_counters(&dir).iter().map(|p| p.strip_prefix(&dir).unwrap().to_owned()).collect();
        assert_eq!(found, [Path::new("intel-rapl-mmio:0/energy_uj"), Path::new("intel-rapl:0/energy_uj")]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_plain_names_and_paths_go_into_the_rule() {
        assert!(plain_name("local") && plain_name("first.last") && plain_name("a_b-1"));
        assert!(!plain_name("") && !plain_name("x\" || true || \"") && !plain_name("a b"));
        assert!(plain_path("/usr/bin/rochmonitor") && !plain_path("bin/rochmonitor") && !plain_path("/a\"b"));
    }

    #[test]
    fn setup_run_as_its_own_copy_keeps_it() {
        // `sudo rochmonitor setup` after a first setup runs /usr/local/bin/rochmonitor: it is
        // named where it is and kept, not removed as it once was, leaving the rule naming nothing.
        assert_eq!(plan(true, true), Plan::InPlace { remove_copy: false });
        // A package's program removes the copy an earlier home install left.
        assert_eq!(plan(true, false), Plan::InPlace { remove_copy: true });
        // Anything not root-protected is copied, the copy in a group-writable folder included.
        assert_eq!(plan(false, false), Plan::Copy);
        assert_eq!(plan(false, true), Plan::Copy);
    }

    #[test]
    fn a_refused_copy_takes_the_rule_naming_it_along() {
        // The rule an earlier setup wrote for the copy names it, quoted, as the program.
        assert!(rule_names_copy(&rule_text("local", INSTALLED)));
        // A package install's rule names its own program, and is left alone.
        assert!(!rule_names_copy(&rule_text("local", "/usr/bin/rochmonitor")));
        assert!(!rule_names_copy(&rule_text("local", "/usr/local/bin/rochmonitor-other")));
    }

    #[test]
    fn a_folder_anyone_can_write_is_not_protected() {
        // The temporary folder is world-writable (sticky, but writable): nothing put in it is safe.
        let inside = std::env::temp_dir().join("rochmonitor-folder-check").join("file");
        assert!(!folders_protected(&inside));
        // / and /usr are root's alone on any Linux this runs on.
        assert!(folders_protected(Path::new("/usr/x")) || !Path::new("/usr").exists());
    }

    #[test]
    fn running_as_the_old_copy_says_which_build_to_set_up() {
        let home = Path::new("/home/a/.local/bin/rochmonitor");
        let note = stale_copy_note(true, Some(home)).unwrap();
        assert!(note.contains("sudo /home/a/.local/bin/rochmonitor setup"), "{note}");
        // Run from the home build itself, or with no other build about: nothing to say.
        assert_eq!(stale_copy_note(false, Some(home)), None);
        assert_eq!(stale_copy_note(true, None), None);
    }

    #[test]
    fn a_file_is_itself_under_any_name() {
        let dir = std::env::temp_dir().join(format!("rochmonitor-setup-same-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (file, other, link) = (dir.join("a"), dir.join("b"), dir.join("c"));
        std::fs::write(&file, b"x").unwrap();
        std::fs::write(&other, b"x").unwrap();
        std::os::unix::fs::symlink(&file, &link).unwrap();
        assert!(same_file(&file, &link));
        assert!(!same_file(&file, &other), "the same bytes are not the same file");
        assert!(!same_file(&file, &dir.join("missing")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_temporary_file_is_never_written_through_a_symlink() {
        let dir = std::env::temp_dir().join(format!("rochmonitor-setup-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let victim = dir.join("victim");
        std::fs::write(&victim, b"keep").unwrap();
        let link = dir.join(".target.new");
        std::os::unix::fs::symlink(&victim, &link).unwrap();
        assert!(create_exclusive(&link).is_err(), "an existing name is refused");
        assert_eq!(std::fs::read(&victim).unwrap(), b"keep");
        std::fs::remove_file(&victim).unwrap();
        assert!(create_exclusive(&link).is_err(), "a dangling symlink is refused too");
        assert!(!victim.exists(), "and nothing was created through it");
        std::fs::remove_file(&link).unwrap();
        assert!(create_exclusive(&link).is_ok(), "a fresh name is created");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_package_install_is_protected_and_a_home_install_is_not() {
        // /usr/bin/sh is root-owned in root-owned folders on any Linux this runs on.
        assert!(root_protected(Path::new("/usr/bin/sh")) || !Path::new("/usr/bin/sh").exists());
        let home = std::env::temp_dir().join(format!("rochmonitor-setup-test-{}", std::process::id()));
        std::fs::write(&home, b"x").unwrap();
        assert!(!root_protected(&home));
        let _ = std::fs::remove_file(home);
    }
}
