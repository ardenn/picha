//! The `picha import` command.

use std::path::Path;

use jiff::ZonedDateTime;
use picha_core::{
    CancellationToken,
    config::{self, Config},
    database::{self, Database},
    import::{ImportEvent, Summary, import},
};

/// Imports what is new in `source`, printing progress. This blocks until it is done.
pub fn run(source: &Path) -> anyhow::Result<Summary> {
    let import_folder = Config::load(&config::default_path()?)?.import_folder()?;
    let database = Database::open(&database::default_path()?)?;
    let now = ZonedDateTime::now();
    // Ctrl+C stops the whole program instead.
    let never_cancelled = CancellationToken::new();

    println!("Importing into {}", import_folder.display());
    let summary = import(
        &database,
        source,
        &import_folder,
        &now,
        &never_cancelled,
        print_event,
    )?;
    println!(
        "{} imported, {} skipped, {} failed",
        summary.imported, summary.skipped, summary.failed
    );
    Ok(summary)
}

fn print_event(event: ImportEvent) {
    match event {
        ImportEvent::Found { files } => println!("Checking {files} files"),
        ImportEvent::Importing { path } => println!("Importing {}", path.display()),
        // `{:#}` includes the underlying causes.
        ImportEvent::Failed { error } => eprintln!("Failed: {:#}", anyhow::Error::from(error)),
        // Too many to list one by one; the summary counts them.
        ImportEvent::Hashing { .. }
        | ImportEvent::Imported { .. }
        | ImportEvent::Skipped { .. } => {}
    }
}
