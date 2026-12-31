//! What the engine writes to its error output. The program around it keeps that in a file, and
//! people send that file to others. So the user's own folder becomes "~". What comes behind
//! "Users" or "home", a folder in "media", a number in "user" and what looks like a mail address
//! become "*". The rest of a path stays. The name of a file goes only when it stands directly in
//! "Users" or "home", or looks like an address: "icon@2x.png" does, "part@0.2mm.3mf" does not.
//! The program around the engine has the same rule for its own log.

use std::backtrace::Backtrace;
use std::ffi::OsStr;
use std::fmt::Arguments;
use std::io::Write;
use std::process::{Command, Stdio};

/// `eprintln!`, with the names taken out (`without_names`).
macro_rules! say {
    ($($part:tt)*) => {
        $crate::plain_log::say(format_args!($($part)*))
    };
}

pub fn say(line: Arguments) {
    let line = without_names(&line.to_string(), &home_folder());
    // Nothing is left to tell it to when this fails.
    let _ = writeln!(std::io::stderr().lock(), "{line}");
}

/// Makes a panic say what happened and where, without the names.
pub fn mask_panics() {
    std::panic::set_hook(Box::new(|panic| {
        let thread = std::thread::current();
        say!("thread '{}' {panic}", thread.name().unwrap_or("<unnamed>"));
        if std::env::var_os("RUST_BACKTRACE").is_some_and(|v| v != "0") {
            say!("stack backtrace:\n{}", Backtrace::force_capture());
        }
    }));
}

/// A program whose error output is not kept: it would go into the same file as ours, as it is.
pub fn quiet(program: impl AsRef<OsStr>) -> Command {
    let mut command = Command::new(program);
    command.stderr(Stdio::null());
    command
}

fn home_folder() -> String {
    let name = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(name)
        .map(|home| home.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn is_separator(c: u8) -> bool {
    c == b'/' || c == b'\\'
}

fn in_name(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_' || c == b'-' || c >= 0x80
}

fn is_letter(c: u8) -> bool {
    in_name(c) && !c.is_ascii_digit() && c != b'_' && c != b'-'
}

/// Whether `text` has `word` at this place, in any capitals and with any separators. On Linux
/// that can mean another folder, and then a name too many is taken out.
fn has_at(text: &[u8], at: usize, word: &[u8]) -> bool {
    text.get(at..at + word.len()).is_some_and(|here| {
        here.iter()
            .zip(word)
            .all(|(&a, &b)| a.eq_ignore_ascii_case(&b) || (is_separator(a) && is_separator(b)))
    })
}

/// The name of the folder in front of the entry that begins here is `word`.
fn is_in(text: &[u8], entry: usize, word: &[u8]) -> bool {
    let mut end = entry;
    while end > 0 && is_separator(text[end - 1]) {
        end -= 1;
    }
    end < entry
        && end > word.len()
        && is_separator(text[end - word.len() - 1])
        && has_at(text, end - word.len(), word)
}

/// Where the mail address ends whose "@" is here. The place of the "@" when there is no name of
/// a server behind it: that has a full stop with two letters behind it, and "part@0.2mm.3mf"
/// has not.
fn end_of_address(text: &[u8], at: usize) -> usize {
    let mut end = at + 1;
    let mut dot = None;
    while end < text.len() && ((in_name(text[end]) && text[end] != b'_') || text[end] == b'.') {
        if text[end] == b'.'
            && end > at + 1
            && end + 2 < text.len()
            && is_letter(text[end + 1])
            && is_letter(text[end + 2])
        {
            dot = Some(end);
        }
        end += 1;
    }
    while end > at + 1 && text[end - 1] == b'.' {
        end -= 1; // of the sentence
    }
    if dot.is_some() {
        end
    } else {
        at
    }
}

/// The text as it goes into the log.
pub fn without_names(text: &str, home: &str) -> String {
    let text = text.as_bytes();
    let home = home.trim_end_matches(['/', '\\']).as_bytes();
    // One pass that only appends, because nobody knows how long the text of an error can get.
    let mut out: Vec<u8> = Vec::with_capacity(text.len());
    let mut at = 0;
    while at < text.len() {
        if !home.is_empty() && has_at(text, at, home) {
            let end = at + home.len();
            // Not the folder of somebody whose name only begins the same. A full stop can end
            // a sentence or go on with a name.
            let next = end + usize::from(text.get(end) == Some(&b'.'));
            if !text.get(next).is_some_and(|&c| in_name(c)) {
                out.push(b'~');
                at = end;
                continue;
            }
        }
        if at > 0 && is_separator(text[at - 1]) && !is_separator(text[at]) {
            let mut end = at;
            let media = is_in(text, at, b"media");
            if media || is_in(text, at, b"users") || is_in(text, at, b"home") {
                // Whoever it is, and however it is spelled.
                while end < text.len()
                    && !is_separator(text[end])
                    && !b"\"<>|?*:\r\n\0".contains(&text[end])
                {
                    end += 1;
                }
            } else if is_in(text, at, b"user") {
                while end < text.len() && text[end].is_ascii_digit() {
                    end += 1;
                }
            }
            // People have folders called "Media", so there a name is only taken out when it is
            // that of a folder. After a space the separator begins another path.
            if media && (end == text.len() || !is_separator(text[end]) || text[end - 1] == b' ') {
                end = at;
            }
            if end > at {
                out.push(b'*');
                at = end;
                continue;
            }
        }
        if text[at] == b'@' {
            // The folder of a cloud drive has the address of its account in its name.
            let in_address = |c: u8| in_name(c) || matches!(c, b'.' | b'+' | b'%');
            let end = end_of_address(text, at);
            if end > at && out.last().is_some_and(|&c| in_address(c)) {
                while out.last().is_some_and(|&c| in_address(c)) {
                    out.pop();
                }
                out.push(b'*');
                at = end;
                continue;
            }
        }
        out.push(text[at]);
        at += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Output;
    use std::time::{Duration, Instant};

    const ROLE: &str = "ONSLICER_PLAIN_LOG_TEST";
    const HOME: &str = if cfg!(windows) {
        "C:\\data\\made.up"
    } else {
        "/data/made.up"
    };

    /// This test program once more, for what really arrives on its error output.
    fn again(role: &str) -> (Output, String) {
        let out = Command::new(std::env::current_exe().unwrap())
            .args(["plain_log::tests::the_other_run", "--exact", "--ignored"])
            .args(["--nocapture", "--test-threads=1"])
            .env(ROLE, role)
            .env(if cfg!(windows) { "USERPROFILE" } else { "HOME" }, HOME)
            .env_remove("RUST_BACKTRACE")
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stderr).into_owned();
        (out, text)
    }

    fn file_error() -> String {
        let file = std::path::Path::new(HOME)
            .join("onslicer-is-not-here")
            .join("user")
            .join("1234567890")
            .join("a.json");
        let e = std::fs::metadata(&file).unwrap_err();
        format!("cannot read {}: {e}", file.display())
    }

    #[test]
    #[ignore = "run by the tests that read its error output"]
    fn the_other_run() {
        match std::env::var(ROLE).as_deref() {
            Ok("line") => say!("{}", file_error()),
            Ok("child") => {
                let mut child = quiet(std::env::current_exe().unwrap());
                child
                    .args(["plain_log::tests::the_other_run", "--exact", "--ignored"])
                    .args(["--nocapture", "--test-threads=1"])
                    .env(ROLE, "line");
                assert!(child.status().unwrap().success());
            }
            Ok("panic") => {
                mask_panics();
                panic!("{}", file_error());
            }
            _ => {}
        }
    }

    #[test]
    fn a_line_on_the_error_output_has_no_names() {
        let (out, text) = again("line");
        assert!(out.status.success(), "{text}");
        assert!(!text.contains("made.up"), "{text}");
        assert!(!text.contains("1234567890"), "{text}");
        // The rest still says what is wrong.
        assert!(text.contains("onslicer-is-not-here"), "{text}");
        assert!(text.starts_with("cannot read ~"), "{text}");
    }

    #[test]
    fn a_panic_has_no_names_and_ends_the_run_as_before() {
        let (out, text) = again("panic");
        assert_eq!(out.status.code(), Some(101), "{text}");
        assert!(!text.contains("made.up"), "{text}");
        assert!(!text.contains("1234567890"), "{text}");
        // The thread, the place and the message.
        assert!(
            text.starts_with("thread 'plain_log::tests::the_other_run' panicked at src"),
            "{text}"
        );
        assert!(text.contains("plain_log.rs:"), "{text}");
        assert!(text.contains("cannot read ~"), "{text}");
        assert!(!text.contains("stack backtrace"), "{text}");
    }

    #[test]
    fn the_program_masks_panics_before_anything_else() {
        let code = include_str!("lib.rs");
        let at = |part: &str| code.find(part).unwrap();
        assert!(at("plain_log::mask_panics();") < at("match embedded_mode()"));
    }

    #[test]
    fn a_quiet_program_writes_nothing_to_the_error_output() {
        let (out, text) = again("child");
        assert!(out.status.success(), "{text}");
        assert_eq!(text, "");
        // Both runs have run their test.
        let said = String::from_utf8_lossy(&out.stdout);
        assert_eq!(said.matches("1 passed").count(), 2, "{said}");
    }

    #[test]
    fn the_file_manager_is_started_quietly() {
        let body = |code: &'static str, function: &str| {
            let start = &code[code.find(function).unwrap()..];
            &start[..start.find("\n}\n").unwrap()]
        };
        let reveal = body(include_str!("slicers.rs"), "pub fn reveal(");
        let open = body(include_str!("commands.rs"), "pub async fn open_exports(");
        for (code, starts) in [(reveal, 2), (open, 1)] {
            assert_eq!(code.matches("plain_log::quiet(").count(), starts, "{code}");
            assert!(!code.contains("Command::new("), "{code}");
        }
    }

    #[test]
    fn only_whole_folder_names_are_taken_out() {
        let bob = "/data/bob";
        let clean = |text: &str| without_names(text, bob);
        assert_eq!(
            clean("copy: \"/data/bob/a.3mf\", \"/data/bob/b.3mf\""),
            "copy: \"~/a.3mf\", \"~/b.3mf\""
        );
        assert_eq!(without_names("/data/bob", "/data/bob/"), "~");
        assert_eq!(
            clean("/data/bobby/a.3mf /data/bob/b.3mf"),
            "/data/bobby/a.3mf ~/b.3mf"
        );
        assert_eq!(clean("/data/bob.smith/a.3mf"), "/data/bob.smith/a.3mf");
        assert_eq!(
            without_names("nothing to take out", ""),
            "nothing to take out"
        );
        assert_eq!(clean(""), "");
        assert_eq!(without_names("/a/b", "/"), "/a/b");
        assert_eq!(
            without_names("D:/people/BOB/a.3mf", "D:\\people\\bob"),
            "~/a.3mf"
        );
        // Whatever ends the name.
        for end in [
            ". The app ends.",
            ".",
            "\n",
            "\t",
            "<",
            ">",
            "|",
            "&",
            " x",
            "'",
        ] {
            assert_eq!(clean(&format!("{bob}{end}")), format!("~{end}"));
        }
    }

    #[test]
    fn a_home_folder_in_another_spelling_is_taken_out() {
        for (text, home, clean) in [
            (
                "C:\\Users\\LONGNA~1\\AppData\\Local\\Temp\\x",
                "C:\\Users\\longname.person",
                "C:\\Users\\*\\AppData\\Local\\Temp\\x",
            ),
            (
                "C:\\\\Users\\\\bob\\\\a",
                "C:\\Users\\bob",
                "C:\\\\Users\\\\*\\\\a",
            ),
            ("/users/Bob/a", "/data/x", "/users/*/a"),
            (
                "\"/home/b o b\": it is not there",
                "",
                "\"/home/*\": it is not there",
            ),
            ("file:///Users/b%20o%20b/a", "", "file:///Users/*/a"),
            (
                "/Users/bob.smith/a and /Users/bob/b",
                "/Users/bob",
                "/Users/*/a and ~/b",
            ),
            ("/x/Users", "", "/x/Users"),
            ("/x/allusers/a /x/homes/a", "", "/x/allusers/a /x/homes/a"),
        ] {
            assert_eq!(without_names(text, home), clean, "{text}");
        }
    }

    #[test]
    fn what_looks_like_a_mail_address_is_taken_out() {
        for (text, home, clean) in [
            (
                "/data/bob/Library/CloudStorage/GoogleDrive-b.o+b@example.com/My Drive/a.3mf",
                "/data/bob",
                "~/Library/CloudStorage/*/My Drive/a.3mf",
            ),
            (
                "signed in as bob@mail.example.com. The app ends.",
                "",
                "signed in as *. The app ends.",
            ),
            (
                "\"b\u{f6}b@example.com\", <a@example.com>",
                "",
                "\"*\", <*>",
            ),
            ("/Users/bob@example.com/a", "", "/Users/*/a"),
            (
                "a @ b.c, a@b, @example.com, a@.com, a@",
                "",
                "a @ b.c, a@b, @example.com, a@.com, a@",
            ),
            ("/x/bob@example.com.3mf", "", "/x/*"),
            // Nothing tells it from an address.
            ("/x/icon@2x.png", "", "/x/*"),
        ] {
            assert_eq!(without_names(text, home), clean, "{text}");
        }
        // Usual names of files for a printer.
        for file in [
            "/x/bracket@0.2mm.3mf",
            "/x/part@v2.3mf",
            "/x/part@v2.3mf.",
            "/x/part@1.c",
        ] {
            assert_eq!(without_names(file, ""), file);
        }
    }

    #[test]
    fn the_users_name_in_the_place_of_a_drive_is_taken_out() {
        assert_eq!(without_names("/media/bob/disk/a", ""), "/media/*/disk/a");
        assert_eq!(
            without_names("/run/media/bob/disk/a", ""),
            "/run/media/*/disk/a"
        );
        assert_eq!(without_names("/x/multimedia/bob", ""), "/x/multimedia/bob");
        // A file in a folder that the user calls so.
        for file in [
            "D:\\Media\\part.3mf",
            "\"/x/Media/my part.3mf\", \"/x/y\"",
            "/x/Media/part.3mf to /x/y",
        ] {
            assert_eq!(without_names(file, ""), file);
        }
    }

    #[test]
    fn the_number_of_an_account_is_taken_out() {
        for (text, clean) in [
            (
                "/x/user/12/filament and /x/user/default",
                "/x/user/*/filament and /x/user/default",
            ),
            ("C:\\x\\user\\12", "C:\\x\\user\\*"),
            ("C:\\x/user\\12", "C:\\x/user\\*"),
            ("C:\\x\\user/12", "C:\\x\\user/*"),
            ("/x/user/user/12", "/x/user/user/*"),
            ("/x/superuser/12", "/x/superuser/12"),
        ] {
            assert_eq!(without_names(text, ""), clean);
        }
    }

    #[test]
    fn other_spellings_of_a_path() {
        for (text, home, clean) in [
            ("C:\\USERS\\Bob\\a", "", "C:\\USERS\\*\\a"),
            ("/HOME/bob/a", "", "/HOME/*/a"),
            // As Windows writes a long path.
            ("\\\\?\\C:\\Users\\bob\\a", "", "\\\\?\\C:\\Users\\*\\a"),
            ("C:/Users\\bob/a", "", "C:/Users\\*/a"),
            ("C:\\people\\bob\\a", "C:\\people\\bob\\", "~\\a"),
            ("/Users/J\u{fc}rgen M\u{fc}ller/a", "", "/Users/*/a"),
            ("/data/j\u{fc}rgen/a", "/data/j\u{fc}rgen", "~/a"),
            (
                "/data/j\u{fc}rgen\u{df}/a",
                "/data/j\u{fc}rgen",
                "/data/j\u{fc}rgen\u{df}/a",
            ),
            ("/home/bob\0/a", "", "/home/*\0/a"),
        ] {
            assert_eq!(without_names(text, home), clean, "{text}");
        }
    }

    #[test]
    fn a_name_is_taken_out_as_a_whole() {
        // "_" and "%" are part of a name.
        assert_eq!(without_names("bob_smith@example.com", ""), "*");
        assert_eq!(without_names("b%20o@example.com", ""), "*");
        assert_eq!(without_names("/data/bob_x/a", "/data/bob"), "/data/bob_x/a");
    }

    #[test]
    fn a_long_line_takes_no_longer_for_each_name_in_it() {
        let text = "/user/12".repeat(1_000_000);
        let start = Instant::now();
        assert!(without_names(&text, "/data/bob") == "/user/*".repeat(1_000_000));
        let ats = "@".repeat(4_000_000);
        assert!(without_names(&ats, "") == ats);
        let long = "a".repeat(4_000_000) + "@example.com";
        assert!(without_names(&long, "") == "*");
        assert!(start.elapsed() < Duration::from_secs(20));
    }
}
