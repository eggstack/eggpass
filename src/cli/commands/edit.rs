use std::process::Command;

use crate::cli::{CommandError, Context};
use crate::config;

/// The selected editor may include arguments, but is never run through a shell.
/// Invalid edited config is reported without replacing the existing file.
pub fn edit(context: &Context) -> Result<(), CommandError> {
    let path = context.paths.config_file().to_path_buf();
    config::ensure_config_file(&path).map_err(|err| CommandError::new(err.to_string()))?;

    let editor = pick_editor()?;

    let status = Command::new(&editor.program)
        .args(&editor.arguments)
        .arg(&path)
        .status()
        .map_err(|err| CommandError::new(format!("could not run `{}`: {err}", editor.label)))?;

    if !status.success() {
        return Err(CommandError::new(format!(
            "`{}` exited with {status}; the configuration was left unchanged",
            editor.label
        )));
    }

    match config::Config::load(&path) {
        Ok(_) => {
            println!("The configuration is valid.");
            Ok(())
        }
        Err(err) => Err(CommandError::new(format!(
            "the configuration is not valid, and was left unchanged: {err}"
        ))),
    }
}

struct Editor {
    label: String,
    program: String,
    arguments: Vec<String>,
}

/// Unbalanced quotes are errors, not a silent fallback to another editor.
fn pick_editor() -> Result<Editor, CommandError> {
    for variable in ["EDITOR", "VISUAL"] {
        let Ok(value) = std::env::var(variable) else {
            continue;
        };
        let value = value.trim().to_string();
        if value.is_empty() {
            continue;
        }
        let parts = split_editor_command(&value).map_err(|reason| {
            CommandError::new(format!("{variable} is not usable: {reason}: `{value}`"))
        })?;
        let Some((program, arguments)) = parts.split_first() else {
            continue;
        };
        return Ok(Editor {
            label: value,
            program: program.clone(),
            arguments: arguments.to_vec(),
        });
    }

    for candidate in ["helix", "vim", "nano"] {
        if is_installed(candidate) {
            return Ok(Editor {
                label: candidate.to_string(),
                program: candidate.to_string(),
                arguments: Vec::new(),
            });
        }
    }

    Ok(Editor {
        label: "vi".to_string(),
        program: "vi".to_string(),
        arguments: Vec::new(),
    })
}

/// Whitespace and quotes group arguments; no shell expansion occurs.
/// Backslashes escape only quotes, backslashes, or whitespace, preserving Windows paths.
fn split_editor_command(value: &str) -> Result<Vec<String>, &'static str> {
    let mut parts = Vec::new();
    let mut word = String::new();
    let mut started = false;
    let mut quote: Option<char> = None;
    let mut characters = value.chars();

    while let Some(character) = characters.next() {
        match quote {
            Some(delimiter) => {
                if character == delimiter {
                    quote = None;
                } else if character == '\\' {
                    push_escaped(&mut word, characters.next());
                } else {
                    word.push(character);
                }
            }
            None => match character {
                '"' | '\'' => {
                    quote = Some(character);
                    started = true;
                }
                '\\' => {
                    started = true;
                    push_escaped(&mut word, characters.next());
                }
                character if character.is_whitespace() => {
                    if started {
                        parts.push(std::mem::take(&mut word));
                        started = false;
                    }
                }
                character => {
                    started = true;
                    word.push(character);
                }
            },
        }
    }

    if quote.is_some() {
        return Err("an unbalanced quote");
    }
    if started {
        parts.push(word);
    }
    Ok(parts)
}

fn push_escaped(word: &mut String, next: Option<char>) {
    match next {
        Some(character)
            if character == '"'
                || character == '\''
                || character == '\\'
                || character.is_whitespace() =>
        {
            word.push(character);
        }
        Some(character) => {
            word.push('\\');
            word.push(character);
        }
        None => word.push('\\'),
    }
}

/// Whether a program is on the `PATH`.
fn is_installed(program: &str) -> bool {
    let Ok(path) = std::env::var("PATH") else {
        return false;
    };
    path.split(':')
        .filter(|directory| !directory.is_empty())
        .any(|directory| {
            let candidate = std::path::Path::new(directory).join(program);
            candidate.is_file()
        })
}

#[cfg(test)]
mod tests {
    use super::split_editor_command;

    fn split(value: &str) -> Vec<String> {
        split_editor_command(value).expect("the value splits")
    }

    #[test]
    fn an_editor_value_splits_into_a_program_and_arguments() {
        assert_eq!(split("vim -u NONE"), ["vim", "-u", "NONE"]);
        assert_eq!(split("code -w"), ["code", "-w"]);
        assert_eq!(
            split(r#""path with spaces/ed" -f"#),
            ["path with spaces/ed", "-f"]
        );
    }

    #[test]
    fn backslashes_that_escape_nothing_are_kept() {
        // `\t` and `\e` are not escapes here; treating them as escapes
        // would mangle a Windows path into something that cannot launch.
        assert_eq!(split(r#"C:\tools\ed.exe"#), [r#"C:\tools\ed.exe"#]);
        assert_eq!(
            split(r#""C:\Program Files\ed\ed.exe""#),
            [r#"C:\Program Files\ed\ed.exe"#]
        );
        assert_eq!(split(r#""a\"b""#), ["a\"b"]);
        assert_eq!(split(r"one\ two"), ["one two"]);
    }

    #[test]
    fn an_unbalanced_quote_is_an_error_rather_than_a_fallback() {
        let error = split_editor_command(r#""unbalanced"#).unwrap_err();
        assert!(error.contains("quote"), "{error}");
    }

    #[test]
    fn a_blank_value_splits_to_nothing() {
        assert!(split("   ").is_empty());
        assert!(split("").is_empty());
    }
}
