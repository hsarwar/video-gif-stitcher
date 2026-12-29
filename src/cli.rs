//! The command line: `video-gif-stitcher gif movie.mp4 --auto 9x1s`.

use std::io::{IsTerminal, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::commands::{self, Args, Command};

const ALL: [&Command; 4] = [
    &commands::INFO,
    &commands::FRAME,
    &commands::GIF,
    &commands::VIDEO,
];

/// Runs one command and returns the exit code: 1 if it failed, 2 if misused.
pub fn run(words: &[String]) -> i32 {
    let name = words.first().map_or("help", |w| w.as_str());
    let asks_help = |w: &String| w == "--help" || w == "-h";
    if name == "mcp" {
        return match crate::mcp::run() {
            Ok(()) => 0,
            Err(e) => fail(&e, 1),
        };
    }
    let Some(command) = ALL.into_iter().find(|c| c.name == name) else {
        if matches!(name, "help" | "--help" | "-h") {
            println!("{}", overview());
            return 0;
        }
        return fail(&format!("Unknown command '{name}'\n\n{}", overview()), 2);
    };
    if words.iter().any(asks_help) {
        println!("{}", details(command));
        return 0;
    }
    let args = match parse(command, &words[1..]) {
        Ok(args) => args,
        Err(e) => {
            return fail(&format!("{e}\nSee: video-gif-stitcher {name} --help"), 2);
        }
    };
    match execute(command, &args) {
        Ok(text) => {
            println!("{text}");
            0
        }
        Err(e) => fail(&e, 1),
    }
}

fn fail(message: &str, code: i32) -> i32 {
    eprintln!("{message}");
    code
}

fn execute(command: &Command, args: &Args) -> Result<String, String> {
    crate::media::init_ffmpeg()?;
    let cancel = Arc::new(AtomicBool::new(false));
    let stop = Arc::clone(&cancel);
    // Ctrl+C stops the work and cleans up instead of leaving partial files.
    ctrlc::set_handler(move || stop.store(true, Ordering::SeqCst)).map_err(|e| e.to_string())?;
    match command.name {
        "info" => commands::info(args),
        "frame" => commands::save_frames(args, &cancel),
        "video" => commands::video(args, &cancel),
        _ => {
            let live = std::io::stderr().is_terminal();
            let clear = || eprint!("\r\x1b[K");
            let result = commands::gif(args, &cancel, &|fraction, status| {
                if live {
                    clear();
                    eprint!("{:3.0}%  {status}", fraction * 100.0);
                    let _ = std::io::stderr().flush();
                }
            });
            if live {
                clear();
            }
            result
        }
    }
}

fn parse(command: &Command, words: &[String]) -> Result<Args, String> {
    let mut video = None;
    let mut options = Vec::new();
    let mut words = words.iter();
    while let Some(word) = words.next() {
        let word = if word == "-o" { "--output" } else { word };
        let Some(option) = word.strip_prefix("--") else {
            if video.replace(PathBuf::from(word)).is_some() {
                return Err(format!("Unexpected '{word}'. Give one video"));
            }
            continue;
        };
        let (name, inline) = match option.split_once('=') {
            Some((name, value)) => (name, Some(value.to_owned())),
            None => (option, None),
        };
        let switch = command
            .options
            .iter()
            .any(|o| o.name == name && o.value.is_empty());
        let value = match inline {
            Some(_) if switch => return Err(format!("--{name} takes no value")),
            Some(value) => value,
            None if switch => String::new(),
            None => words
                .next()
                .filter(|v| !v.starts_with("--"))
                .ok_or_else(|| format!("--{name} needs a value"))?
                .clone(),
        };
        options.push((name.to_owned(), value));
    }
    Args::new(command, video.ok_or("Give a video file")?, options)
}

fn overview() -> String {
    let mut text = String::from(
        "GIF Stitcher. Run without a command to open the app.\n\n\
         video-gif-stitcher COMMAND VIDEO [OPTIONS]\n\n",
    );
    for command in ALL {
        text += &format!("  {:<7}{}\n", command.name, command.help);
    }
    text += "  mcp    Run as an MCP server, so an AI assistant can use these commands\n\n\
             Examples:\n  \
             video-gif-stitcher gif movie.mp4 --auto 9x1s --sheet 3x3 --stamp top-left\n  \
             video-gif-stitcher gif movie.mp4 --clip 1:20-1:22 --clip 5:03-5:04 -o cut.gif\n\n\
             Options of a command: video-gif-stitcher gif --help";
    text
}

fn details(command: &Command) -> String {
    let mut text = format!(
        "{}\n\nvideo-gif-stitcher {} VIDEO{}",
        command.help,
        command.name,
        if command.options.is_empty() {
            ""
        } else {
            " [OPTIONS]\n"
        }
    );
    for option in command.options {
        let short = if option.name == "output" { "-o, " } else { "" };
        let left = format!("{short}--{} {}", option.name, option.value);
        let more = if option.repeats {
            ". Can be repeated"
        } else {
            ""
        };
        text += &format!("\n  {left:<22}  {}{more}", option.help);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_line(command: &Command, line: &str) -> Result<Args, String> {
        // Any existing file will do. Parsing never opens it.
        let line = line.replace("VIDEO", "Cargo.toml");
        let words: Vec<_> = line.split(' ').map(str::to_owned).collect();
        parse(command, &words)
    }

    #[test]
    fn words_become_options() {
        let line = "VIDEO --clip 1-2 --clip=3-4 --fps 12 -o a.gif --overwrite";
        let args = parse_line(&commands::GIF, line).unwrap();
        assert_eq!(args.get("clip"), Some("1-2"));
        assert_eq!(args.get("output"), Some("a.gif"));
        assert_eq!(args.get("overwrite"), Some(""));
        for (line, problem) in [
            ("--clip 1-2", "Give a video"),
            ("VIDEO other.mp4", "Unexpected"),
            ("VIDEO --nope 1", "Unknown option"),
            ("VIDEO --fps", "needs a value"),
            ("VIDEO --fps --overwrite", "needs a value"),
            ("VIDEO --fps 1 --fps 2", "only once"),
            ("VIDEO --overwrite=no", "takes no value"),
            ("missing.mp4", "No such file"),
        ] {
            let error = parse_line(&commands::GIF, line).unwrap_err();
            assert!(error.contains(problem), "{line}: {error}");
        }
    }
}
