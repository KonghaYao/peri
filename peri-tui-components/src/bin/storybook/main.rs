//! Interactive storybook for `peri-tui-components`.
//!
//! Run with `./dev-tui.sh` from the repository root; the script pins the
//! patched dependency graph and `--locked`, so it never rewrites `Cargo.lock`.
//!
//! Mouse is the primary input; sidebar navigation also accepts Up/Down,
//! PageUp/PageDown and Tab; `q`, `Esc` and `Ctrl-C` quit.

mod app;
mod charts;
mod composer;
mod stories;

use std::io;

use crate::stories::STORIES;

fn list_entries() -> impl Iterator<Item = (&'static str, &'static str)> {
    STORIES.iter().flat_map(|story| {
        story
            .variants
            .iter()
            .map(move |variant| (story.key, variant.key))
    })
}

fn list_stories() {
    for (story, variant) in list_entries() {
        println!("{story}\t{variant}");
    }
}

/// 未知 story/variant 的 key 只写 stderr；stdout 不产生可被当成快照的内容。
fn unknown_key(kind: &str, value: &str) -> io::Error {
    eprintln!("unknown {kind}: {value}");
    eprintln!("available story/variant keys:");
    for story in STORIES {
        for variant in story.variants {
            eprintln!("{}\t{}", story.key, variant.key);
        }
    }
    io::Error::new(
        io::ErrorKind::InvalidInput,
        format!("unknown {kind}: {value}"),
    )
}

fn story_arg(args: &[String]) -> Option<&str> {
    args.iter()
        .position(|arg| arg == "--story")
        .and_then(|index| args.get(index + 1))
        .map(String::as_str)
}

fn variant_arg(args: &[String]) -> Option<&str> {
    args.iter()
        .position(|arg| arg == "--variant")
        .and_then(|index| args.get(index + 1))
        .map(String::as_str)
}

fn size_arg(args: &[String], flag: &str) -> Option<u16> {
    args.iter()
        .position(|arg| arg == flag)
        .and_then(|index| args.get(index + 1))
        .and_then(|value| value.parse().ok())
        .filter(|value| *value > 0)
}

fn print_help() {
    println!(
        "peri-tui storybook\n\n\
         USAGE:\n    storybook [OPTIONS]\n\n\
         OPTIONS:\n\
         \x20   --story <key>   start on a story\n\
         \x20   --variant <key> start on a variant\n\
         \x20   --theme <mode>  dark (default) or light\n\
         \x20   --list          list story/variant keys\n\
         \x20   --dump          render one screen to stdout (default 100x32)\n\
         \x20   --dump-all      render every story and variant to stdout\n\
         \x20   --width <n>     dump width (default 100)\n\
         \x20   --height <n>    dump height (default 32)\n\
         \x20   -h, --help      show this help\n\n\
         MOUSE:\n\
         \x20   click story / variant   switch views\n\
         \x20   click preview           use the component (caret, selection)\n\
         \x20   expand / split          hide or restore the sidebar\n\
         \x20   wheel over stories      scroll the story/variant list\n\
         \x20   wheel over preview      scroll list / scrollbar / document\n\
         \x20   drag bottom bar         pan wide Mermaid diagrams\n\n\
         KEYS:\n\
         \x20   Up / Down               move the selected story or variant\n\
         \x20   PageUp / PageDown       page through the story/variant list\n\
         \x20   Tab / Shift-Tab         switch between stories and variants\n\
         \x20   q / Esc / Ctrl-C        quit (other keys edit a focused TextArea)\n\
         \n\
         An overflowing Stories panel shows a scrollbar with ▲/▼ arrows.\n\
         While a TextArea variant is focused, editing keys keep priority;\n\
         Esc and Ctrl-C still quit.\n\
         In interactive examples, click or press Enter to use the preview.\n\
         Tab cycles controls. Esc closes a popup or returns to the sidebar.\n\
         Ctrl-C always exits."
    );
}

fn main() -> io::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|arg| arg == "--list") {
        list_stories();
        return Ok(());
    }
    if args.iter().any(|arg| arg == "--help" || arg == "-h") {
        print_help();
        return Ok(());
    }
    if let Some(index) = args.iter().position(|arg| arg == "--theme") {
        match args.get(index + 1).map(String::as_str) {
            Some("dark") => (),
            Some("light") => stories::init_light_theme(),
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "--theme expects dark or light",
                ));
            }
        }
    }
    let width = size_arg(&args, "--width").unwrap_or(100);
    let height = size_arg(&args, "--height").unwrap_or(32);
    if args.iter().any(|arg| arg == "--dump-all") {
        app::dump_all(width, height);
        return Ok(());
    }
    let story = match story_arg(&args) {
        Some(value) => match STORIES
            .iter()
            .position(|story| story.key.eq_ignore_ascii_case(value))
        {
            Some(index) => index,
            None => return Err(unknown_key("story", value)),
        },
        None => 0,
    };
    let variant = match variant_arg(&args) {
        Some(value) => match STORIES[story]
            .variants
            .iter()
            .position(|variant| variant.key.eq_ignore_ascii_case(value))
        {
            Some(index) => index,
            None => return Err(unknown_key("variant", value)),
        },
        None => 0,
    };
    if args.iter().any(|arg| arg == "--dump") {
        app::dump_one(story, variant, width, height);
        return Ok(());
    }
    app::run(story, variant)
}
