//! The `picha import` command.

use std::{io::Write, path::Path, time::Instant};

use jiff::ZonedDateTime;
use picha_core::{
    CancellationToken,
    config::{self, Config},
    database::Database,
    import::{ImportEvent, ReadingPace, SkipReason, Step, Summary, import, preview},
};

use crate::output::{Output, note};

/// Imports what is new in `source`, or only works out what that would do if this is a dry run. This blocks until it is
/// done.
pub fn run(source: &Path, is_dry_run: bool, is_verbose: bool) -> anyhow::Result<Summary> {
    let import_folder = Config::load(&config::default_path()?)?.import_folder()?;
    let database = Database::open_default()?;
    let now = ZonedDateTime::now();
    let mut output = Output::new(is_verbose);
    // Ctrl+C stops the whole program instead.
    let cancel = CancellationToken::new();

    let folder = import_folder.display();
    if is_dry_run {
        output.line(format_args!(
            "Previewing an import into {folder}. Nothing will be copied."
        ));
    } else {
        output.line(format_args!("Importing into {folder}"));
    }
    let mut pace = ReadingPace::default();
    let on_event = |event| {
        show(&mut output, &mut pace, event);
        // An import is still worth finishing if nobody reads the output, but a preview isn't.
        if is_dry_run && output.is_broken() {
            cancel.cancel();
        }
    };
    let summary = if is_dry_run {
        preview(&database, source, &import_folder, &now, &cancel, on_event)?
    } else {
        import(&database, source, &import_folder, &now, &cancel, on_event)?
    };
    output.line(format_args!(
        "{} {}, {} skipped, {} failed",
        summary.imported,
        if is_dry_run {
            "would be imported"
        } else {
            "imported"
        },
        summary.skipped,
        summary.failed
    ));
    output.finish()?;
    Ok(summary)
}

fn show(output: &mut Output<impl Write, impl Write>, pace: &mut ReadingPace, event: ImportEvent) {
    match event {
        ImportEvent::Recorded { .. } => {}
        ImportEvent::Found { files } => output.found(files),
        ImportEvent::Remaining { files } => output.left(files),
        ImportEvent::Hashing { .. } => show_reading(output, pace, "Checking"),
        ImportEvent::Importing { .. } => show_reading(output, pace, "Importing"),
        ImportEvent::Reading(reading) => {
            pace.apply(reading, Instant::now());
            if let Some(file) = reading.file {
                let action = match file.step {
                    Step::Checking => "Checking",
                    Step::Noting | Step::Declining => "Noting",
                    Step::Copying => "Importing",
                    Step::CheckingCopy => "Checking the copy of",
                };
                show_reading(output, pace, action);
            }
        }
        ImportEvent::Imported { from, to } => {
            output.detail(format_args!(
                "Imported {} to {}",
                from.display(),
                to.display()
            ));
            output.file_finished();
        }
        ImportEvent::Planned { from, to } => {
            output.detail(format_args!(
                "Would import {} to {}",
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
                SkipReason::InImmich => "already in Immich",
                SkipReason::Declined | SkipReason::DeclinedBefore => "you chose not to import it",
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

fn show_reading(output: &mut Output<impl Write, impl Write>, pace: &ReadingPace, action: &str) {
    match pace.latest() {
        Some(reading) if reading.total > 0 => {
            let now = Instant::now();
            let percent = reading.done * 100 / reading.total;
            let note = note(percent, pace.speed(now), pace.time_left(now));
            output.progress_with(action, &note);
        }
        _ => output.progress(action),
    }
}
