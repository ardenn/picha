//! The `picha import` command.

use std::{io::Write, path::Path};

use jiff::ZonedDateTime;
use picha_core::{
    CancellationToken,
    config::{self, Config},
    database::{self, Database},
    import::{ImportEvent, SkipReason, Summary, import},
};

use crate::output::Output;

/// Imports what is new in `source`. This blocks until it is done.
pub fn run(source: &Path, is_verbose: bool) -> anyhow::Result<Summary> {
    let import_folder = Config::load(&config::default_path()?)?.import_folder()?;
    let database = Database::open(&database::default_path()?)?;
    let now = ZonedDateTime::now();
    let mut output = Output::new(is_verbose);
    // Ctrl+C stops the whole program instead.
    let never_cancelled = CancellationToken::new();

    output.line(format_args!("Importing into {}", import_folder.display()));
    let summary = import(
        &database,
        source,
        &import_folder,
        &now,
        &never_cancelled,
        |event| show(&mut output, event),
    )?;
    output.line(format_args!(
        "{} imported, {} skipped, {} failed",
        summary.imported, summary.skipped, summary.failed
    ));
    output.finish()?;
    Ok(summary)
}

fn show(output: &mut Output<impl Write, impl Write>, event: ImportEvent) {
    match event {
        ImportEvent::Found { files } => output.found(files),
        ImportEvent::Hashing { .. } => output.progress("Checking"),
        ImportEvent::Importing { .. } => output.progress("Importing"),
        ImportEvent::Imported { from, to } => {
            output.detail(format_args!(
                "Imported {} to {}",
                from.display(),
                to.display()
            ));
            output.file_finished();
        }
        ImportEvent::Skipped { path, reason } => {
            let reason = match reason {
                SkipReason::AlreadyImported => "already imported",
                SkipReason::Duplicate => "the same as another file",
                SkipReason::SidecarAlone => "its photo or video isn't being imported",
            };
            output.detail(format_args!("Skipped {}: {reason}", path.display()));
            output.file_finished();
        }
        ImportEvent::Failed { error } => {
            output.failure(error);
            output.file_finished();
        }
    }
}
