// SPDX-License-Identifier: GPL-3.0-or-later

//! Quotes arguments for shell commands that the app and CLI print for the user to copy.

/// Quotes `arg` for POSIX shells (sh, bash, zsh).
pub fn posix(arg: &str) -> String {
    // Single-quoted strings cannot contain a single quote, so each `'` in `arg` closes the current
    // string, emits an escaped quote, and opens a new one.
    format!("'{}'", arg.replace('\'', r"'\''"))
}

/// Quotes `arg` for PowerShell.
pub fn powershell(arg: &str) -> String {
    // PowerShell also treats typographic single quotes (U+2018, U+2019, U+201A, U+201B) as quote
    // delimiters. Doubling a quote inside a single-quoted string escapes it.
    let mut quoted = String::from("'");
    for c in arg.chars() {
        if matches!(c, '\'' | '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}') {
            quoted.push(c);
        }
        quoted.push(c);
    }
    quoted.push('\'');
    quoted
}

#[cfg(test)]
mod tests {
    use super::*;

    const ARGS: &[&str] = &[
        "",
        "-",
        "a b",
        "$HOME",
        "`ls`",
        "$(ls)",
        "it's",
        "it\u{2019}s \u{2018}\u{201A}\u{201B}",
        "\"",
        "a;b|c&d",
        "~/x",
        "=x",
        "@x,y",
        "*?[a]{b}",
        "#x",
        "!x",
        "%PATH%",
        "\\a\\",
        "\u{e9}",
    ];

    /// Passes each quoted argument to `sh` and verifies that it prints the original string.
    #[cfg(unix)]
    #[test]
    fn sh_reads_back_each_argument() {
        use std::process::Command;
        for arg in ARGS {
            let output = Command::new("sh")
                .arg("-c")
                .arg(format!("printf '%s' {}", posix(arg)))
                .output()
                .unwrap();
            assert_eq!(
                String::from_utf8_lossy(&output.stdout),
                *arg,
                "{}",
                posix(arg)
            );
        }
    }

    /// Passes each quoted argument to a Windows PowerShell function and checks that it receives the
    /// original string. Output is printed as numeric UTF-16 code units to avoid mangling by the
    /// console code page.
    #[cfg(windows)]
    #[test]
    fn powershell_reads_back_each_argument() {
        use std::process::Command;
        let mut script = String::from(
            "function Show { '[' + (([string]$args[0]).ToCharArray().ForEach({ [int]$_ }) -join ',') + ']' }\n",
        );
        for arg in ARGS {
            script += &format!("Show {}\n", powershell(arg));
        }
        let path = std::env::temp_dir().join(format!("shell-quote-{}.ps1", std::process::id()));
        // Windows PowerShell 5.1 needs a UTF-8 BOM to read the script as UTF-8.
        std::fs::write(&path, format!("\u{feff}{script}")).unwrap();
        let output = Command::new("powershell")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
            ])
            .arg(&path)
            .output()
            .unwrap();
        std::fs::remove_file(&path).unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let lines: Vec<&str> = stdout.lines().collect();
        assert_eq!(
            lines.len(),
            ARGS.len(),
            "{stdout}{}",
            String::from_utf8_lossy(&output.stderr)
        );
        for (arg, line) in ARGS.iter().zip(lines) {
            let expected: Vec<String> = arg.encode_utf16().map(|unit| unit.to_string()).collect();
            assert_eq!(
                line,
                format!("[{}]", expected.join(",")),
                "{}",
                powershell(arg)
            );
        }
    }
}
