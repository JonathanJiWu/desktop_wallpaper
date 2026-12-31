//! The `wallpaper` command.

use std::io::{self, Write};
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{Value, json};

use crate::app::App;
use crate::desktop::Shown;
use crate::monitor::Monitor;
use crate::own::{Choice, key_page};
use crate::picture::Size;
use crate::source::Source;
use crate::store::{Collection, Destination, Mode};
use crate::sync::{Event, LocalImage, Report};
use crate::{Error, files, text};

/// Name, arguments and purpose of every command. An empty name separates groups in the help.
const COMMANDS: &[(&str, &str, &str)] = &[
    ("add", "<link>", "Add a GitHub repository, or one folder of it, and download it"),
    ("pick", "<link> [to <place>]", "Add a single wallpaper to pc, to repository or to both"),
    ("refresh", "[collection]", "Get what is new in one collection, or in all of them"),
    ("remove", "<collection>", "Remove a collection and its downloaded wallpapers"),
    ("list", "[collection]", "List the collections, or the wallpapers in one of them"),
    ("search", "[words]", "Find public wallpaper repositories on GitHub"),
    ("enable", "<collection>", "Use a collection in the slideshow"),
    ("disable", "<collection>", "Leave a collection out of the slideshow"),
    ("", "", ""),
    ("start", "", "Start the slideshow"),
    ("stop", "", "Pause the slideshow"),
    ("next", "", "Change to the next wallpaper now"),
    ("previous", "", "Go back to the previous wallpaper"),
    ("set", "<file> [on <monitor>]", "Show one particular wallpaper, for example on monitor 2"),
    ("interval", "[time]", "How often to change: 10m, 2h, 1d (at first 30m)"),
    ("mode", "[mode]", "fill, fit, stretch, center, tile or span (at first fill)"),
    ("", "", ""),
    ("status", "", "Show what is going on"),
    ("startup", "[on|off]", "Start the slideshow when you sign in to Windows"),
    ("folder", "[path]", "Where to keep the wallpapers; moves the ones you have"),
    ("limit", "[size|none]", "Most to download per collection (at first 2GB)"),
    ("repository", "[link|none]", "Your own repository on GitHub, for wallpapers you pick"),
    ("open", "", "Open the window"),
    ("exit", "", "Close the tray icon; the slideshow rests until you start it"),
];

pub struct Terminal<'a> {
    pub out: &'a mut (dyn Write + Send),
    pub err: &'a mut (dyn Write + Send),
    /// Reads a line that nobody else should see.
    pub read_secret: &'a dyn Fn() -> io::Result<String>,
    /// Whether someone is watching, so that live progress makes sense.
    pub interactive: bool,
    pub cancel: &'a AtomicBool,
}

enum Failure {
    /// The command was wrong; the text says how it should be.
    Usage(String),
    Failed(Error),
    /// Something went wrong that has been reported already.
    Reported,
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        Failure::Failed(error)
    }
}

/// Happens when the reader of a pipe goes away, as in `wallpaper list | select -First 1`.
impl From<io::Error> for Failure {
    fn from(_: io::Error) -> Self {
        Failure::Reported
    }
}

/// Runs one command and returns the exit code: 0 for success, 1 if it failed, 2 if the command
/// itself was wrong.
pub fn run(args: &[String], app: &App, terminal: &mut Terminal) -> i32 {
    let message = match execute(args, app, terminal) {
        Ok(()) => return 0,
        Err(Failure::Reported) => return 1,
        Err(Failure::Failed(error)) => (1, error.to_string()),
        Err(Failure::Usage(text)) => (2, text),
    };
    let _ = writeln!(terminal.err, "{}", message.1);
    message.0
}

fn execute(args: &[String], app: &App, terminal: &mut Terminal) -> Result<(), Failure> {
    let mut args: Vec<&str> = args.iter().map(String::as_str).collect();
    let is_json = |arg: &&str| *arg == "--json";
    let json = args.iter().any(is_json);
    args.retain(|arg| !is_json(arg));
    if args.is_empty() || args.iter().any(|arg| ["help", "--help", "-h", "-?", "/?"].contains(arg)) {
        return Ok(help(terminal.out)?);
    }

    let typed = args.remove(0).to_lowercase();
    let command = match typed.as_str() {
        "download" | "update" => "refresh",
        "browse" => "search",
        "prev" => "previous",
        "pause" => "stop",
        "resume" => "start",
        "quit" => "exit",
        "version" | "--version" | "-v" => {
            return Ok(writeln!(terminal.out, "wallpaper {}", env!("CARGO_PKG_VERSION"))?);
        }
        other => other,
    };
    let Some((_, syntax, _)) = COMMANDS.iter().find(|(name, ..)| !name.is_empty() && *name == command) else {
        return Err(Failure::Usage(format!("There is no command \"{typed}\". See: wallpaper help")));
    };
    if let Some(option) = args.iter().find(|arg| arg.starts_with("--")) {
        return Err(Failure::Usage(format!("There is no option {option}. See: wallpaper help")));
    }
    let usage = || Failure::Usage(format!("Use it like this: wallpaper {command} {syntax}").trim_end().to_string());
    let given = args.join(" ");
    if (syntax.is_empty() && !given.is_empty()) || (syntax.starts_with('<') && given.is_empty()) {
        return Err(usage());
    }

    // The key can be forgotten in any case, for example while the program is uninstalled.
    let is_goodbye = command == "repository" && given.eq_ignore_ascii_case("none");
    if !["open", "exit", "startup"].contains(&command) && !is_goodbye {
        // Better no answer than one as if there were no collections.
        app.store.load()?;
    }
    if ["add", "refresh", "search", "pick", "repository"].contains(&command) {
        app.sign_in();
    }

    let out = &mut *terminal.out;
    match command {
        "add" => add(app, &given, terminal)?,
        "pick" => pick(app, &args, terminal)?,
        "refresh" => refresh(app, &given, terminal)?,
        "remove" => {
            let collection = app.find(&given)?;
            app.remove(&collection)?;
            writeln!(out, "Removed {}.", collection.name())?;
        }
        "list" if given.is_empty() => list(app, json, out)?,
        "list" => list_wallpapers(app, &app.find(&given)?, json, out)?,
        "search" => search(app, &given, json, out)?,
        "enable" | "disable" => {
            let collection = app.find(&given)?;
            app.set_enabled(&collection, command == "enable")?;
            let now = if command == "enable" { "is now part of" } else { "is no longer part of" };
            writeln!(out, "{} {now} the slideshow.", collection.name())?;
        }

        "start" => {
            app.start()?;
            writeln!(
                out,
                "The slideshow is running. The wallpaper changes {}.",
                text::every(app.settings().interval_minutes)
            )?;
            if app.due().is_none() {
                writeln!(out, "There are no wallpapers to show yet. Add some with: wallpaper add <link>")?;
            }
        }
        "stop" => {
            app.stop()?;
            writeln!(out, "The slideshow is paused. Continue with: wallpaper start")?;
        }
        "next" | "previous" => {
            if command == "next" {
                app.next()?
            } else {
                app.previous()?
            };
            now_showing(app, out)?;
        }
        "set" => {
            let (name, monitor) = split_monitor(&args);
            app.show(&find_wallpaper(app, &name)?, monitor, MAIN_MONITOR)?;
            now_showing(app, out)?;
        }
        "interval" => {
            if !given.is_empty() {
                app.set_interval(parse_interval(&given).ok_or_else(usage)?)?;
            }
            writeln!(out, "The wallpaper changes {}.", text::every(app.settings().interval_minutes))?;
        }
        "mode" => {
            if !given.is_empty() {
                let wrong = || Failure::Usage(format!("Choose one of: {}", mode_names().join(", ").to_lowercase()));
                app.set_mode(Mode::parse(&given).ok_or_else(wrong)?)?;
            }
            writeln!(out, "Display mode: {}", app.settings().mode.name())?;
        }

        "status" => status(app, json, out)?,
        "startup" => {
            match given.to_lowercase().as_str() {
                "" => {}
                "on" => app.system.set_starts_with_windows(true)?,
                "off" => app.system.set_starts_with_windows(false)?,
                _ => return Err(usage()),
            }
            writeln!(out, "Start with Windows: {}", on_off(app.system.starts_with_windows()))?;
        }
        "folder" => {
            if !given.is_empty() {
                // "D:\\Wallpapers\\" arrives with the closing quote, which the backslash protects.
                let folder = std::path::absolute(Path::new(given.trim_end_matches('"')))
                    .map_err(|error| Error::new(error.to_string()))?;
                app.set_folder(&folder, terminal.cancel)?;
            }
            writeln!(out, "Wallpapers are kept in {}", app.folder(&app.settings()).display())?;
        }
        "limit" => {
            if !given.is_empty() {
                app.set_limit(parse_limit(&given).ok_or_else(usage)?)?;
            }
            writeln!(out, "Most to download per collection: {}", limit_text(app.settings().limit_mb))?;
            if !given.is_empty() {
                writeln!(out, "This applies from the next refresh on: wallpaper refresh")?;
            }
        }
        "repository" => repository(app, &given, terminal)?,
        "open" => app.system.open_window()?,
        "exit" => {
            app.system.stop_background();
            if app.system.background_running() {
                let help = "The tray icon doesn't react. Task Manager can end it: WallpaperManager.exe";
                return Err(Error::new(help).into());
            }
            writeln!(out, "Closed. Start again with: wallpaper start")?;
        }
        _ => unreachable!("every command in the table is handled"),
    }
    Ok(())
}

fn help(out: &mut dyn Write) -> io::Result<()> {
    writeln!(out, "Wallpaper Manager {}: wallpapers from public GitHub repositories\n", env!("CARGO_PKG_VERSION"))?;
    for (name, syntax, purpose) in COMMANDS {
        let command = format!("wallpaper {name} {syntax}");
        if name.is_empty() { writeln!(out)? } else { writeln!(out, "  {command:<35} {purpose}")? }
    }
    writeln!(
        out,
        "\nA collection can be given by its number in the list, its name, or part of its name.\n\
         Monitors are counted from the left.\n\
         list, search and status can answer in JSON for use in scripts:\n\n  \
         wallpaper list --json | ConvertFrom-Json\n\n\
         To begin:\n\n  wallpaper add https://github.com/owner/repository\n  wallpaper start"
    )
}

fn add(app: &App, link: &str, terminal: &mut Terminal) -> Result<(), Failure> {
    if Source::parse_file(link).is_some() {
        let help = "That link is to a single file. To add only this wallpaper, use: wallpaper pick <link>";
        return Err(Error::new(help).into());
    }
    let name = Source::parse(link)?.name();
    let (_, report) = with_progress(&name, true, terminal, |on_event, cancel| app.add(link, None, on_event, cancel))?;
    finish_download(app, "", &report, terminal)?;
    if !app.settings().slideshow || !app.system.background_running() {
        writeln!(terminal.out, "The slideshow isn't running. Start it with: wallpaper start")?;
    }
    Ok(())
}

/// Adds the one wallpaper that a link leads to.
fn pick(app: &App, args: &[&str], terminal: &mut Terminal) -> Result<(), Failure> {
    let (link, place) = match args {
        [link @ .., "to", place] if !link.is_empty() => (link, Some(*place)),
        link => (link, None),
    };
    let to = match place.map(str::to_lowercase).as_deref() {
        None => app.settings().add_to,
        Some("both") => Destination::Both,
        Some("pc") => Destination::Pc,
        Some("repository" | "repo" | "github") => Destination::Repository,
        Some(_) => return Err(Failure::Usage("Choose one of: to pc, to repository, to both".into())),
    };
    if to.is_in_repository() && app.settings().repository.is_none() {
        let help = "You haven't connected a repository of your own yet. Do that with: wallpaper repository <link>\n\
                    Or add it only to this PC: wallpaper pick <link> to pc";
        return Err(Error::new(help).into());
    }
    let help = "Give the link of a single picture, as your browser shows it: \
                https://github.com/owner/repository/blob/main/picture.jpg";
    let (source, path) = Source::parse_file(&link.join(" ")).ok_or_else(|| Failure::Usage(help.into()))?;
    // Only its folder, which is quicker if the repository is very large, and whose name may begin with a
    // dot.
    let folder = path.rsplit_once('/').map_or("", |(folder, _)| folder).to_string();
    let listing = app.github.list_images(&Source { folder, ..source.clone() })?;
    let image = listing.images.into_iter().find(|image| image.path == path);
    let image = image.ok_or_else(|| Error::new(format!("{} has no wallpaper called {path}.", source.name())))?;
    let choice = Choice { source, commit: listing.commit, images: vec![image], to };
    let added =
        with_progress(&path, false, terminal, |on_event, cancel| app.add_choice(&choice, &|_| None, on_event, cancel))?;
    if added.error.is_some() || added.end.is_some() {
        writeln!(terminal.err, "{}", added.text())?;
        return Err(Failure::Reported);
    }
    Ok(writeln!(terminal.out, "{}", added.text())?)
}

/// Shows, connects or disconnects the user's own repository.
fn repository(app: &App, link: &str, terminal: &mut Terminal) -> Result<(), Failure> {
    if link.eq_ignore_ascii_case("none") {
        app.disconnect()?;
        writeln!(terminal.out, "Your repository is no longer connected. Its wallpapers stay where they are.")?;
        return Ok(());
    }
    if link.is_empty() {
        let text = match app.settings().repository {
            Some(repository) => format!("Wallpapers you pick are added to {}.", repository.name()),
            None => "You haven't connected a repository of your own. Do that with: wallpaper repository <link>".into(),
        };
        return Ok(writeln!(terminal.out, "{text}")?);
    }
    Source::parse(link)?;
    // The key may be known from the last time.
    let mut result = if app.github.key().is_some() { Some(app.connect(link, None, &|| true)) } else { None };
    if let Some(Err(error @ Error::Other(_))) = &result {
        writeln!(terminal.out, "{error}\n")?;
        result = None;
    }
    let source = match result {
        Some(result) => result?,
        None => {
            writeln!(
                terminal.out,
                "To add wallpapers to your repository, you need a key from GitHub. This page is already filled in; \
                 only choose the repository under \"Repository access\":\n\n  {}\n\nPaste the key and press Enter:",
                key_page(link)
            )?;
            let key = (terminal.read_secret)()?;
            if key.trim().is_empty() {
                return Err(Error::new("Nothing has changed.").into());
            }
            app.connect(link, Some(&key), &|| true)?
        }
    };
    Ok(writeln!(terminal.out, "Connected. Wallpapers you pick are added to {}.", source.name())?)
}

fn refresh(app: &App, wanted: &str, terminal: &mut Terminal) -> Result<(), Failure> {
    let collections = if wanted.is_empty() { app.settings().collections } else { vec![app.find(wanted)?] };
    if collections.is_empty() {
        writeln!(terminal.out, "{NO_COLLECTIONS}")?;
    }
    let mut failed = false;
    for collection in collections {
        if terminal.cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled.into());
        }
        let name = collection.name();
        let result =
            with_progress(&name, false, terminal, |on_event, cancel| app.refresh(&collection, on_event, cancel));
        match result {
            Ok(report) => failed |= finish_download(app, &format!("{name}: "), &report, terminal).is_err(),
            Err(error) => {
                writeln!(terminal.err, "{name}: {error}")?;
                failed = true;
            }
        }
    }
    if failed { Err(Failure::Reported) } else { Ok(()) }
}

const NO_COLLECTIONS: &str = "There are no collections yet. Add one with: wallpaper add <link>\n\
                              To find some: wallpaper search";

/// Runs a download while showing how far it has got on a line of its own.
fn with_progress<T>(
    name: &str,
    announce: bool,
    terminal: &mut Terminal,
    download: impl FnOnce(&(dyn Fn(Event) + Sync), &AtomicBool) -> crate::Result<T>,
) -> crate::Result<T> {
    let interactive = terminal.interactive;
    let out = Mutex::new(&mut *terminal.out);
    let on_event = |event| {
        let mut out = out.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let _ = match event {
            Event::Found { total, bytes, .. } if announce => {
                writeln!(out, "{name}: {}, {} to download", text::count(total, "wallpaper"), text::size(bytes))
            }
            Event::Progress { done, to_download, bytes } if interactive => {
                write!(out, "\r{:<78}\r", format!("{name}: {done} of {to_download}, {}", text::size(bytes)))
                    .and_then(|()| out.flush())
            }
            Event::Break { minutes } if interactive => {
                write!(out, "\r{:<78}\r", text::a_break(minutes)).and_then(|()| out.flush())
            }
            _ => Ok(()),
        };
    };
    let result = download(&on_event, terminal.cancel);
    if interactive {
        let _ = write!(terminal.out, "\r{:78}\r", "");
    }
    result
}

fn finish_download(app: &App, prefix: &str, report: &Report, terminal: &mut Terminal) -> Result<(), Failure> {
    let text = text::report(report, app.settings().limit_mb);
    if report.error.is_some() || report.cancelled {
        writeln!(terminal.err, "{prefix}{text}")?;
        return Err(Failure::Reported);
    }
    Ok(writeln!(terminal.out, "{prefix}{text}")?)
}

fn list(app: &App, json: bool, out: &mut dyn Write) -> Result<(), Failure> {
    let settings = app.settings();
    let collections = settings.collections.iter().enumerate().map(|(index, collection)| {
        let images = app.images(&settings, collection);
        (index + 1, collection, images.len(), images.iter().map(|image| image.size).sum::<u64>())
    });
    if json {
        let to_json = |(number, collection, count, bytes): (usize, &Collection, usize, u64)| {
            json!({
                "number": number,
                "name": collection.name(),
                "link": collection.source.as_ref().map(Source::url),
                "enabled": collection.enabled,
                "wallpapers": count,
                "available": collection.total,
                "bytes": bytes,
                "folder": app.folder(&settings).join(&collection.dir),
            })
        };
        return print_json(out, &collections.map(to_json).collect());
    }
    if settings.collections.is_empty() {
        return Ok(writeln!(out, "{NO_COLLECTIONS}")?);
    }
    writeln!(out, "  #  On?  Wallpapers     Size  Collection")?;
    for (number, collection, count, bytes) in collections {
        let on = on_off(collection.enabled);
        let count = text::grouped(count as u64);
        writeln!(out, "{number:>3}  {on:<3}  {count:>10}  {:>7}  {}", text::size(bytes), collection.name())?;
    }
    Ok(())
}

fn list_wallpapers(app: &App, collection: &Collection, json: bool, out: &mut dyn Write) -> Result<(), Failure> {
    let settings = app.settings();
    let images = app.images(&settings, collection);
    if json {
        let folder = app.folder(&settings).join(&collection.dir);
        let to_json = |image: &LocalImage| json!({ "name": image.path, "bytes": image.size, "file": files::join(&folder, &image.path) });
        return print_json(out, &images.iter().map(to_json).collect());
    }
    writeln!(out, "{}: {}", collection.name(), text::count(images.len(), "wallpaper"))?;
    for image in images {
        writeln!(out, "  {}", image.path)?;
    }
    Ok(())
}

fn search(app: &App, words: &str, json: bool, out: &mut dyn Write) -> Result<(), Failure> {
    let found = app.search(words)?;
    if json {
        return print_json(out, &serde_json::to_value(&found).unwrap_or_default());
    }
    if found.is_empty() {
        return Ok(writeln!(out, "Nothing was found. Try other words.")?);
    }
    writeln!(out, "  Stars     Size  Repository")?;
    for repo in found {
        let size = text::size(repo.megabytes << 20);
        let about: String = repo.about.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(60).collect();
        writeln!(out, "{:>7}  {size:>7}  {:<38}  {about}", text::grouped(repo.stars), repo.name)?;
    }
    writeln!(out, "\nAdd one with: wallpaper add <repository>")?;
    Ok(())
}

/// A point on the main monitor, wherever the others are.
const MAIN_MONITOR: (i32, i32) = (0, 0);

/// Understands `mountain.jpg on 2`, where the last two words say which monitor is meant.
fn split_monitor(args: &[&str]) -> (String, Option<usize>) {
    if let [name @ .., "on", number] = args
        && let (false, Ok(number)) = (name.is_empty(), number.parse())
    {
        return (name.join(" "), Some(number));
    }
    (args.join(" "), None)
}

fn now_showing(app: &App, out: &mut dyn Write) -> Result<(), Failure> {
    let (settings, state) = app.store.load()?;
    for Shown { monitor, image } in app.shown(&settings, &state) {
        let place = monitor.map(|(number, _)| format!(" on monitor {number}")).unwrap_or_default();
        writeln!(out, "Now showing {}{place}", app.describe(&settings, &image))?;
    }
    Ok(())
}

fn status(app: &App, json: bool, out: &mut dyn Write) -> Result<(), Failure> {
    let (settings, state) = app.store.load()?;
    let enabled: Vec<_> = settings.collections.iter().filter(|collection| collection.enabled).collect();
    let wallpapers: usize = enabled.iter().map(|collection| app.images(&settings, collection).len()).sum();
    let (running, due) = (app.system.background_running(), app.due());
    let shown = app.shown(&settings, &state);
    if json {
        let file = |image: &str| Some(app.file(&settings, image)).filter(|file| file.is_file());
        let current = shown.first().map(|shown| shown.image.as_str());
        let describe_monitor = |(number, monitor): (usize, Monitor)| {
            let is_there = |shown: &&Shown| shown.monitor.as_ref().is_none_or(|(other, _)| *other == number);
            let current = shown.iter().find(is_there).map(|shown| shown.image.as_str());
            json!({
                "number": number,
                "width": monitor.size.width,
                "height": monitor.size.height,
                "current": current,
                "current_file": current.and_then(file),
            })
        };
        let status = json!({
            "slideshow": settings.slideshow,
            "running": running,
            "interval_minutes": settings.interval_minutes,
            "mode": settings.mode.name(),
            "current": current,
            "current_file": current.and_then(file),
            "monitors": (1..).zip(app.system.monitors()).map(describe_monitor).collect::<Vec<_>>(),
            "last_change": state.changed,
            "next_change": due,
            "collections": settings.collections.len(),
            "enabled_collections": enabled.len(),
            "wallpapers": wallpapers,
            "folder": app.folder(&settings),
            "repository": settings.repository.as_ref().map(Source::url),
            "limit_mb": settings.limit_mb,
            "starts_with_windows": app.system.starts_with_windows(),
            "problem": state.problem,
        });
        return print_json(out, &status);
    }
    let every = text::every(settings.interval_minutes);
    let slideshow = match (settings.slideshow, running) {
        (false, _) => format!("paused ({every}). Continue with: wallpaper start"),
        (true, false) => format!("not running ({every}). Start it with: wallpaper start"),
        (true, true) => format!("running, {every}"),
    };
    writeln!(out, "Slideshow      {slideshow}")?;
    if let Some(due) = due.filter(|_| running) {
        writeln!(out, "Next change    {}", app.system.time_text(due.max(app.system.now())))?;
    }
    for Shown { monitor, image } in shown {
        let image = app.describe(&settings, &image);
        match monitor {
            None => writeln!(out, "Wallpaper      {image}")?,
            Some((number, Monitor { size: Size { width, height }, .. })) => {
                writeln!(out, "Monitor {number}      {image} on {width} x {height}")?;
            }
        }
    }
    if let Some(problem) = state.problem {
        writeln!(out, "Problem        {problem}")?;
    }
    writeln!(out, "Display mode   {}", settings.mode.name())?;
    let (some, all) = (enabled.len(), text::count(settings.collections.len(), "collection"));
    writeln!(out, "In rotation    {} from {some} of {all}", text::count(wallpapers, "wallpaper"))?;
    writeln!(out, "Kept in        {}", app.folder(&settings).display())?;
    writeln!(out, "Limit          {} per collection", limit_text(settings.limit_mb))?;
    if let Some(repository) = &settings.repository {
        writeln!(out, "Repository     {}", repository.name())?;
    }
    writeln!(out, "Startup        {}", on_off(app.system.starts_with_windows()))?;
    Ok(())
}

/// Finds the one downloaded wallpaper that `wanted` refers to: a file name, a path or a part of it.
fn find_wallpaper(app: &App, wanted: &str) -> Result<String, Error> {
    let settings = app.settings();
    let wanted = wanted.replace('\\', "/").to_lowercase();
    let of_collection = |collection: &Collection| {
        let images = app.images(&settings, collection);
        images.into_iter().map(|image| format!("{}/{}", collection.dir, image.path)).collect::<Vec<_>>()
    };
    let all: Vec<String> = settings.collections.iter().flat_map(of_collection).collect();
    let matching =
        |test: &dyn Fn(&str) -> bool| all.iter().filter(|image| test(&image.to_lowercase())).collect::<Vec<_>>();
    let mut found = matching(&|image| {
        image == wanted || image.ends_with(&format!("/{wanted}")) || wanted.ends_with(&format!("/{image}"))
    });
    if found.is_empty() {
        found = matching(&|image| image.contains(&wanted));
    }
    match found.as_slice() {
        [] => Err(Error::new(format!("There is no downloaded wallpaper called \"{wanted}\"."))),
        [image] => Ok(image.to_string()),
        several => {
            let names: Vec<_> = several.iter().take(10).map(|image| format!("  {image}")).collect();
            let more = if several.len() > 10 { "\n  ..." } else { "" };
            Err(Error::new(format!("Several wallpapers match. Be more specific:\n{}{more}", names.join("\n"))))
        }
    }
}

/// Understands `30`, `30m`, `2 hours`, `1d`.
fn parse_interval(text: &str) -> Option<u32> {
    let (number, unit) = split_unit(text);
    let minutes = match unit.as_str() {
        "" | "m" | "min" | "mins" | "minute" | "minutes" => 1,
        "h" | "hour" | "hours" => 60,
        "d" | "day" | "days" => 1440,
        _ => return None,
    };
    number.parse::<u32>().ok()?.checked_mul(minutes)
}

/// Understands `500`, `500MB`, `1.5 GB`, `none`. The outer None means it made no sense.
fn parse_limit(text: &str) -> Option<Option<u32>> {
    let (number, unit) = split_unit(text);
    let megabytes = match unit.as_str() {
        "none" if number.is_empty() => return Some(None),
        "" | "m" | "mb" => 1.0,
        "g" | "gb" => 1024.0,
        _ => return None,
    };
    Some(Some((number.parse::<f64>().ok()? * megabytes) as u32))
}

fn split_unit(text: &str) -> (&str, String) {
    let end = text.find(|c: char| !c.is_ascii_digit() && c != '.').unwrap_or(text.len());
    (&text[..end], text[end..].trim().to_lowercase())
}

fn mode_names() -> Vec<&'static str> {
    Mode::ALL.map(Mode::name).to_vec()
}

fn limit_text(megabytes: Option<u32>) -> String {
    megabytes.map_or("no limit".into(), |megabytes| text::size(u64::from(megabytes) << 20))
}

fn on_off(on: bool) -> &'static str {
    if on { "on" } else { "off" }
}

/// Prints JSON using only ASCII, because Windows PowerShell garbles anything else in a pipe.
fn print_json(out: &mut dyn Write, value: &Value) -> Result<(), Failure> {
    let mut text = String::new();
    for c in format!("{value:#}").chars() {
        if c.is_ascii() {
            text.push(c);
        } else {
            c.encode_utf16(&mut [0; 2]).iter().for_each(|unit| text.push_str(&format!("\\u{unit:04x}")));
        }
    }
    Ok(writeln!(out, "{text}")?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::System;
    use crate::store::Mode;
    use crate::testing::{KEY, OwnRepo, World, image};

    struct Output {
        code: i32,
        out: String,
        err: String,
    }

    /// Runs a command line in which the parts are separated by single spaces.
    fn run(world: &World, line: &str) -> Output {
        run_with_secret(world, line, "")
    }

    /// The same with something to type when the command asks for it.
    fn run_with_secret(world: &World, line: &str, secret: &str) -> Output {
        let args: Vec<String> = line.split(' ').filter(|arg| !arg.is_empty()).map(Into::into).collect();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let cancel = AtomicBool::new(false);
        let read_secret: &dyn Fn() -> io::Result<String> = &|| Ok(secret.to_string());
        let mut terminal = Terminal { out: &mut out, err: &mut err, read_secret, interactive: false, cancel: &cancel };
        let code = super::run(&args, &world.app(), &mut terminal);
        Output { code, out: String::from_utf8(out).unwrap(), err: String::from_utf8(err).unwrap() }
    }

    fn ok(world: &World, line: &str) -> String {
        let output = run(world, line);
        assert_eq!((output.code, output.err.as_str()), (0, ""), "{line}: {}", output.out);
        output.out
    }

    fn world() -> World {
        let world = World::new();
        world.publish("octo/walls", 3);
        world.publish("cat/pics", 2);
        world
    }

    #[test]
    fn add_downloads_and_reports() {
        let world = world();
        let out = ok(&world, "add https://github.com/octo/walls");
        assert!(out.contains("octo/walls: 3 wallpapers"), "{out}");
        assert!(out.contains("Downloaded 3 wallpapers."), "{out}");
        assert!(out.contains("wallpaper start"), "tells how to start the slideshow: {out}");
        world.system.background.store(true, Ordering::Relaxed);
        assert!(!ok(&world, "add cat/pics").contains("wallpaper start"));
    }

    const PICTURE: &str = "https://github.com/octo/walls/blob/HEAD/octo-walls-1.png";

    #[test]
    fn a_single_wallpaper_can_be_picked() {
        let world = world();
        assert_eq!(ok(&world, &format!("pick {PICTURE} to pc")), "Added 1 wallpaper to My wallpapers.\n");
        assert_eq!(ok(&world, &format!("pick {PICTURE} to PC")), "You have this wallpaper already.\n");
        let list = ok(&world, "list");
        assert!(list.contains("on            1     2 KB  My wallpapers"), "{list}");
        assert!(ok(&world, "list my").contains("octo-walls-1.png"));
        let list: serde_json::Value = serde_json::from_str(&ok(&world, "list --json")).unwrap();
        assert_eq!((&list[0]["name"], &list[0]["link"]), (&json!("My wallpapers"), &Value::Null));
        assert!(ok(&world, "refresh").contains("My wallpapers: Everything is up to date: 1 wallpaper."));

        for (line, code, hint) in [
            (format!("pick {PICTURE}"), 1, "wallpaper repository <link>"),
            (format!("pick {PICTURE} to moon"), 2, "to pc, to repository, to both"),
            ("pick octo/walls to pc".into(), 2, "/blob/main/picture.jpg"),
            (format!("pick {PICTURE}.png to pc"), 1, "no wallpaper called octo-walls-1.png.png"),
            (format!("add {PICTURE}"), 1, "wallpaper pick"),
        ] {
            let output = run(&world, &line);
            assert_eq!((output.code, output.err.contains(hint)), (code, true), "{line}: {}", output.err);
        }
    }

    #[test]
    fn the_own_repository_can_be_connected_and_used() {
        let world = world();
        *world.http.own.lock().unwrap() = Some(OwnRepo::new("me/walls", &[("best/a.png", &image(1, 900))]));
        assert!(ok(&world, "repository").contains("haven't connected"));

        let output = run_with_secret(&world, "repository me/walls", KEY);
        assert!(output.out.contains("personal-access-tokens/new?name="), "{}", output.out);
        assert!(output.out.ends_with("Connected. Wallpapers you pick are added to me/walls/best.\n"), "{}", output.out);
        assert_eq!(output.code, 0);
        assert!(ok(&world, "repository").contains("added to me/walls/best"));
        assert!(ok(&world, "status").contains("Repository     me/walls/best\n"));
        let status: serde_json::Value = serde_json::from_str(&ok(&world, "status --json")).unwrap();
        assert_eq!(status["repository"], "https://github.com/me/walls/tree/HEAD/best");

        let added = "Added 1 wallpaper to me/walls/best on GitHub and to My wallpapers.\n";
        assert_eq!(ok(&world, &format!("pick {PICTURE}")), added);
        // The key is known now, so there is no question.
        assert_eq!(
            ok(&world, "repository me/walls/new"),
            "Connected. Wallpapers you pick are added to me/walls/new.\n"
        );
        // Where they go if nothing is said is what was chosen last.
        world.app().set_destination(Destination::Repository).unwrap();
        let other = PICTURE.replace("-1.png", "-2.png");
        assert_eq!(ok(&world, &format!("pick {other}")), "Added 1 wallpaper to me/walls/new on GitHub.\n");
        assert!(ok(&world, "repository none").contains("no longer connected"));
        assert_eq!((world.app().settings().repository, world.app().github.key()), (None, None));
    }

    #[test]
    fn the_key_can_be_forgotten_whatever_the_settings_say() {
        let world = world();
        *world.http.own.lock().unwrap() = Some(OwnRepo::new("me/walls", &[("a.png", &image(1, 900))]));
        assert_eq!(run_with_secret(&world, "repository me/walls", KEY).code, 0);
        std::fs::write(world.dir.path().join("settings/settings.json"), "{ oops").unwrap();
        assert!(run(&world, "repository").err.contains("mistake"));
        assert_eq!(run(&world, "repository none").code, 1, "it still says that there is one");
        assert_eq!(world.app().github.key(), None);
    }

    #[test]
    fn a_wallpaper_can_be_picked_from_a_folder_with_a_dot() {
        let world = world();
        world.http.repo("octo/dots", &[(".config/walls/sea.png", &image(1, 900)), ("README.md", b"Hi")]);
        let link = "https://github.com/octo/dots/blob/HEAD/.config/walls/sea.png";
        assert_eq!(ok(&world, &format!("pick {link} to pc")), "Added 1 wallpaper to My wallpapers.\n");
    }

    #[test]
    fn a_key_that_does_not_fit_is_asked_for_again() {
        let world = world();
        *world.http.own.lock().unwrap() = Some(OwnRepo::new("me/walls", &[("a.png", &image(1, 900))]));
        for (secret, hint) in [("wrong", "Contents: Read and write"), ("\r\n", "Nothing has changed")] {
            let output = run_with_secret(&world, "repository me/walls", secret);
            assert_eq!((output.code, output.err.contains(hint)), (1, true), "{}", output.err);
        }
        world.system.set_key(Some("expired")).unwrap();
        let output = run_with_secret(&world, "repository me/walls", KEY);
        assert_eq!((output.code, world.app().github.key().as_deref()), (0, Some(KEY)), "{}", output.err);
        assert!(output.out.starts_with("The key doesn't allow"), "says why it asks: {}", output.out);
        assert_eq!(run(&world, "repository my walls").code, 1);
    }

    #[test]
    fn list_shows_collections_and_their_wallpapers() {
        let world = world();
        assert!(ok(&world, "list").contains("wallpaper add"), "an empty list explains how to begin");
        ok(&world, "add octo/walls");
        ok(&world, "add cat/pics");
        ok(&world, "disable 2");
        let out = ok(&world, "list");
        let lines: Vec<_> = out.lines().map(|line| line.split_whitespace().collect::<Vec<_>>()).collect();
        assert_eq!(lines[1], ["1", "on", "3", "6", "KB", "octo/walls"], "{out}");
        assert_eq!(lines[2], ["2", "off", "2", "4", "KB", "cat/pics"], "{out}");
        let out = ok(&world, "list cat");
        assert!(out.contains("cat-pics-0.png") && out.contains("cat-pics-1.png") && !out.contains("octo"), "{out}");
    }

    #[test]
    fn json_output_is_plain_ascii_json() {
        let world = World::new();
        world.http.repo("octo/walls", &[("été.png", &crate::testing::image(1, 2000))]);
        ok(&world, "add octo/walls");
        for line in ["list --json", "--json list 1", "status --json"] {
            let out = ok(&world, line);
            assert!(out.is_ascii(), "{line}: {out}");
            serde_json::from_str::<serde_json::Value>(&out).expect(line);
        }
        let list: serde_json::Value = serde_json::from_str(&ok(&world, "list --json")).unwrap();
        assert_eq!(
            (&list[0]["name"], &list[0]["enabled"], &list[0]["wallpapers"]),
            (&"octo/walls".into(), &true.into(), &1.into())
        );
        let images: serde_json::Value = serde_json::from_str(&ok(&world, "list 1 --json")).unwrap();
        assert_eq!(images[0]["name"], "été.png");
        let status: serde_json::Value = serde_json::from_str(&ok(&world, "status --json")).unwrap();
        assert_eq!((&status["interval_minutes"], &status["mode"]), (&30.into(), &"Fill".into()));
    }

    #[test]
    fn enable_and_disable_change_the_collection() {
        let world = world();
        ok(&world, "add octo/walls");
        ok(&world, "disable octo/walls");
        assert!(!world.app().settings().collections[0].enabled);
        ok(&world, "enable walls");
        assert!(world.app().settings().collections[0].enabled);
    }

    #[test]
    fn refresh_updates_one_or_all_collections() {
        let world = world();
        ok(&world, "add octo/walls");
        ok(&world, "add cat/pics");
        world.http.forget();
        world.publish("octo/walls", 5);
        world.publish("cat/pics", 4);
        assert!(ok(&world, "refresh octo/walls").contains("Downloaded 2 wallpapers."));
        let out = ok(&world, "download");
        assert!(
            out.contains("octo/walls: Everything is up to date") && out.contains("cat/pics: Downloaded 2"),
            "{out}"
        );
    }

    #[test]
    fn a_failing_refresh_continues_with_the_others_and_fails() {
        let world = world();
        ok(&world, "add octo/walls");
        ok(&world, "add cat/pics");
        world.http.forget();
        world.publish("cat/pics", 3);
        let output = run(&world, "refresh");
        assert_eq!(output.code, 1);
        assert!(
            output.err.contains("octo/walls") && output.out.contains("cat/pics: Downloaded 1"),
            "{}{}",
            output.out,
            output.err
        );
    }

    #[test]
    fn ctrl_c_also_ends_a_refresh_of_the_other_collections() {
        let world = world();
        ok(&world, "add octo/walls");
        ok(&world, "add cat/pics");
        world.http.forget();
        let (mut out, mut err, cancel) = (Vec::new(), Vec::new(), AtomicBool::new(true));
        let read_secret: &dyn Fn() -> io::Result<String> = &|| unreachable!();
        let mut terminal = Terminal { out: &mut out, err: &mut err, read_secret, interactive: false, cancel: &cancel };
        assert_eq!(super::run(&["refresh".into()], &world.app(), &mut terminal), 1);
        assert_eq!(world.http.requests.lock().unwrap().len(), 0);
        assert_eq!(String::from_utf8(err).unwrap(), "Cancelled.\n");
    }

    #[test]
    fn a_mistake_in_the_settings_is_an_error_for_every_command() {
        let world = world();
        ok(&world, "add octo/walls");
        std::fs::write(world.dir.path().join("settings/settings.json"), "{ oops").unwrap();
        for line in ["list", "status", "status --json", "next", "refresh", "add cat/pics", "mode fit"] {
            let output = run(&world, line);
            assert_eq!((output.code, output.err.contains("settings.json")), (1, true), "{line}: {}", output.err);
        }
        for line in ["help", "exit", "startup on", "startup off"] {
            ok(&world, line); // They don't need the settings, and uninstalling needs the last one.
        }
    }

    #[test]
    fn remove_deletes_the_collection() {
        let world = world();
        ok(&world, "add octo/walls");
        assert!(ok(&world, "remove 1").contains("Removed octo/walls"));
        assert!(world.app().settings().collections.is_empty());
    }

    #[test]
    fn the_slideshow_can_be_controlled() {
        let world = world();
        ok(&world, "add octo/walls");
        let first = world.desktop();
        assert!(ok(&world, "next").contains("octo-walls-"));
        assert_ne!(world.desktop(), first);
        ok(&world, "previous");
        assert_eq!(world.desktop(), first);
        ok(&world, "stop");
        assert!(!world.app().settings().slideshow);
        let out = ok(&world, "start");
        assert!(world.app().settings().slideshow && world.system.background_running());
        assert!(out.contains("every 30 minutes"), "{out}");
        ok(&world, "exit");
        assert!(!world.system.background_running());
    }

    #[test]
    fn intervals_are_understood_in_common_forms() {
        let world = world();
        for (text, minutes) in [
            ("45", 45),
            ("10m", 10),
            ("90 min", 90),
            ("2h", 120),
            ("2 hours", 120),
            ("1d", 1440),
            ("1 Day", 1440),
            ("15 minutes", 15),
        ] {
            ok(&world, &format!("interval {text}"));
            assert_eq!(world.app().settings().interval_minutes, minutes, "{text}");
        }
        for text in ["0", "soon", "8d", "5x", "-5", "99999999999", "m"] {
            assert_ne!(run(&world, &format!("interval {text}")).code, 0, "{text}");
        }
        assert_eq!(world.app().settings().interval_minutes, 15);
        assert!(ok(&world, "interval").contains("15 minutes"));
    }

    #[test]
    fn modes_can_be_set_and_wrong_ones_list_the_choices() {
        let world = world();
        ok(&world, "mode SPAN");
        assert_eq!(world.app().settings().mode, Mode::Span);
        assert!(ok(&world, "mode").contains("Span"));
        let output = run(&world, "mode zoom");
        assert_eq!(output.code, 2);
        assert!(output.err.contains("stretch"), "{}", output.err);
    }

    #[test]
    fn a_wallpaper_is_set_by_part_of_its_name() {
        let world = world();
        ok(&world, "add octo/walls");
        ok(&world, "add cat/pics");
        ok(&world, "set PICS-1");
        assert_eq!(world.desktop().unwrap().0, "cat-pics-1.png");
        assert!(run(&world, "set png").err.contains("cat-pics-0.png"), "lists the candidates");
        assert_eq!(run(&world, "set nothing-like-it").code, 1);
    }

    #[test]
    fn limits_are_understood_in_common_forms() {
        let world = world();
        for (text, limit) in
            [("500", Some(500)), ("500MB", Some(500)), ("2 gb", Some(2048)), ("1.5GB", Some(1536)), ("none", None)]
        {
            assert!(ok(&world, &format!("limit {text}")).contains("next refresh"), "says when it takes effect");
            assert_eq!(world.app().settings().limit_mb, limit, "{text}");
        }
        assert_ne!(run(&world, "limit lots").code, 0);
        assert!(ok(&world, "limit").contains("no limit"));
    }

    #[test]
    fn startup_and_folder_can_be_changed() {
        let world = world();
        ok(&world, "startup on");
        assert!(world.system.starts_with_windows());
        ok(&world, "startup off");
        assert!(!world.system.starts_with_windows());
        assert_eq!(run(&world, "startup maybe").code, 2);
        let folder = world.dir.path().join("new place");
        ok(&world, &format!("folder {}", folder.display()));
        assert!(ok(&world, "folder").contains(&folder.display().to_string()));
        let folder = world.dir.path().join("another");
        ok(&world, &format!("folder {}\"", folder.display()));
        assert!(!ok(&world, "folder").contains('"'));
    }

    #[test]
    fn status_tells_the_whole_story() {
        let world = world();
        ok(&world, "add octo/walls");
        let out = ok(&world, "status");
        for part in ["not running", "every 30 minutes", "Fill", "octo-walls-", "3 wallpapers", "wallpapers", "2 GB"] {
            assert!(out.contains(part), "{part} in {out}");
        }
        ok(&world, "start");
        let out = ok(&world, "status");
        assert!(!out.contains("not running") && out.contains("Next change"), "{out}");
        ok(&world, "stop");
        assert!(ok(&world, "status").contains("paused"));
    }

    #[test]
    fn search_lists_repositories_ready_to_be_added() {
        let world = world();
        let items = r#"{"items":[{"full_name":"octo/walls","description":"Nice\nones","stargazers_count":1200,"size":350000}]}"#;
        world.http.reply(
            "api/search/repositories?q=dark%20forest%20wallpapers%20size%3A%3E5000&sort=stars&order=desc&per_page=50",
            200,
            &[],
            items,
        );
        let out = ok(&world, "search dark forest");
        assert!(
            out.contains("octo/walls") && out.contains("1,200") && out.contains("342 MB") && out.contains("Nice ones"),
            "{out}"
        );
        assert!(out.contains("wallpaper add"), "{out}");
    }

    #[test]
    fn mistakes_get_a_helpful_answer_and_exit_code_2() {
        let world = world();
        for (line, hint) in [
            ("frobnicate", "wallpaper help"),
            ("add", "wallpaper add <link>"),
            ("enable", "wallpaper enable <collection>"),
            ("next please", "wallpaper next"),
            ("list --jsno", "--jsno"),
        ] {
            let output = run(&world, line);
            assert_eq!(output.code, 2, "{line}");
            assert!(output.err.contains(hint), "{line}: {}", output.err);
        }
        let output = run(&world, "add nonsense");
        assert_eq!(output.code, 1);
        assert!(output.err.contains("GitHub repository link"), "{}", output.err);
    }

    #[test]
    fn help_covers_every_command() {
        let world = world();
        for line in ["", "help", "--help", "-h", "/?"] {
            let out = ok(&world, line);
            for command in [
                "add", "refresh", "remove", "list", "search", "enable", "disable", "start", "stop", "next", "previous",
                "set", "interval", "mode", "status", "startup", "folder", "limit", "open", "exit",
            ] {
                assert!(out.contains(&format!("wallpaper {command}")), "{command}");
            }
        }
        assert!(ok(&world, "--version").contains(env!("CARGO_PKG_VERSION")));
    }

    #[test]
    fn with_several_monitors_the_answers_say_which_one_is_meant() {
        let world = World::new();
        world.connect(&[("left", 2560, 1440), ("right", 1080, 1920)]);
        world.system.background.store(true, Ordering::Relaxed);
        world.add_pictures("octo/walls", &[(4, "wide", 3840, 2160), (4, "tall", 2160, 3840)]);
        for line in ["next", "previous", "next"] {
            let out = ok(&world, line);
            let [wide, tall] = &world.screens()[..] else { panic!("{out}") };
            let expected =
                format!("Now showing {wide} (octo/walls) on monitor 1\nNow showing {tall} (octo/walls) on monitor 2\n");
            assert_eq!(out, expected);
            assert!(wide.starts_with("wide") && tall.starts_with("tall"), "{out}");
        }
        let [wide, tall] = &world.screens()[..] else { panic!() };
        let out = ok(&world, "status");
        for line in [
            format!("Monitor 1      {wide} (octo/walls) on 2560 x 1440"),
            format!("Monitor 2      {tall} (octo/walls) on 1080 x 1920"),
        ] {
            assert!(out.lines().any(|other| other == line), "{line} is missing in {out}");
        }
        let status: serde_json::Value = serde_json::from_str(&ok(&world, "status --json")).unwrap();
        let monitor = &status["monitors"][1];
        assert_eq!(
            (&monitor["number"], &monitor["width"], &monitor["height"]),
            (&2.into(), &1080.into(), &1920.into())
        );
        assert_eq!(monitor["current"], format!("octo__walls/{tall}"));
        assert!(Path::new(monitor["current_file"].as_str().unwrap()).is_file());
        assert_eq!(status["current"], format!("octo__walls/{wide}"), "the first one, as before");
        assert_eq!(status["current_file"], status["monitors"][0]["current_file"]);

        ok(&world, "mode span");
        assert!(ok(&world, "status").contains(&format!("Wallpaper      {wide} (octo/walls)\n")));
        let status: serde_json::Value = serde_json::from_str(&ok(&world, "status --json")).unwrap();
        assert_eq!(status["monitors"][1]["current"], format!("octo__walls/{wide}"), "the same on all");
    }

    #[test]
    fn a_wallpaper_can_be_set_on_a_particular_monitor() {
        let world = World::new();
        world.connect(&[("left", 1920, 1080), ("right", 1080, 1920)]);
        world.add_pictures("octo/walls", &[(4, "wide", 3840, 2160), (4, "tall", 2160, 3840)]);
        ok(&world, "set tall-1");
        ok(&world, "set wide-1");
        assert_eq!(world.screens(), ["wide-1.png", "tall-1.png"], "each where it suits");
        assert!(ok(&world, "set tall-3 on 1").contains("tall-3.png (octo/walls) on monitor 1"));
        assert_eq!(world.screens(), ["tall-3.png", "tall-1.png"]);
        assert!(run(&world, "set wide-2 on 3").err.contains("There are 2"));
        assert_eq!(run(&world, "set on 2").code, 1);

        assert_eq!(split_monitor(&["a", "b.jpg", "on", "2"]), ("a b.jpg".into(), Some(2)));
        for args in [&["sun on 2"][..], &["cat", "on", "roof.jpg"], &["on", "2"], &["2"]] {
            assert_eq!(split_monitor(args), (args.join(" "), None));
        }
    }
}
