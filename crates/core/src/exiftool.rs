//! One `exiftool` that keeps running, as starting it takes far longer than reading a photo with it.

use std::{
    ffi::OsStr,
    io::{self, ErrorKind},
    os::unix::ffi::OsStrExt,
    path::{self, Path},
    process::Stdio,
};

use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStderr, ChildStdin, ChildStdout, Command},
    sync::{mpsc, oneshot},
};

/// How many requests can wait before a caller has to wait to add another.
const QUEUE: usize = 32;

#[derive(Debug, thiserror::Error)]
pub enum ExiftoolError {
    #[error("could not run `exiftool`, which may not be installed")]
    Start(#[source] io::Error),
    /// It may or may not have done what it was asked. The next request starts it again.
    #[error("`exiftool` stopped unexpectedly")]
    Lost(#[source] io::Error),
    /// Nothing serves requests any more, as happens when Picha closes.
    #[error("`exiftool` is no longer available")]
    Closed,
    #[error("could not work out the full path of a file")]
    Path(#[source] io::Error),
}

/// What `exiftool` printed for one request.
#[derive(Debug, PartialEq, Eq)]
pub struct Answer {
    pub output: Vec<u8>,
    /// Its errors and warnings.
    pub messages: String,
    /// Whether it reported success. It also does when it only gave a warning, even if that means it changed nothing.
    pub is_ok: bool,
}

/// Sends requests to `exiftool`. Clones share the same process, which answers one request at a time.
#[derive(Debug, Clone)]
pub struct Exiftool {
    requests: mpsc::Sender<Request>,
}

#[derive(Debug)]
struct Request {
    /// Everything to write to `exiftool`, apart from the end of the command.
    arguments: Vec<u8>,
    reply: oneshot::Sender<Result<Answer, ExiftoolError>>,
}

impl Exiftool {
    /// Returns a handle, and the task that serves it. The task has to be spawned on a Tokio runtime, and ends when the
    /// last handle is dropped.
    ///
    /// `exiftool` itself starts with the first request.
    pub fn new() -> (Self, impl Future<Output = ()> + Send + 'static) {
        let (sender, receiver) = mpsc::channel(QUEUE);
        (Self { requests: sender }, serve(receiver))
    }

    /// Runs `exiftool` with these options on these files.
    ///
    /// The options can't include `--`, after which it would take every later request for a file name, or `-q`, which
    /// hides where an answer ends.
    ///
    /// If this is cancelled while the request is still waiting for its turn, the request is dropped. Once it has
    /// started, it is finished.
    ///
    /// # Errors
    ///
    /// Returns an error if `exiftool` can't be started or stops halfway. If it runs but reports a failure, that is in
    /// the answer.
    pub async fn run(
        &self,
        options: &[impl AsRef<OsStr>],
        files: &[&Path],
    ) -> Result<Answer, ExiftoolError> {
        let mut arguments = Vec::new();
        for option in options {
            push_argument(&mut arguments, option.as_ref().as_bytes());
        }
        for file in files {
            // Starts with a slash, so it can't be taken for an option.
            let file = path::absolute(file).map_err(ExiftoolError::Path)?;
            push_argument(&mut arguments, file.as_os_str().as_bytes());
        }
        let (reply, answer) = oneshot::channel();
        self.requests
            .send(Request { arguments, reply })
            .await
            .map_err(|_| ExiftoolError::Closed)?;
        answer.await.map_err(|_| ExiftoolError::Closed)?
    }
}

/// Adds an argument on a line of its own. After `#[CSTR]`, a line can hold any text, including escaped line breaks.
fn push_argument(arguments: &mut Vec<u8>, argument: &[u8]) {
    arguments.extend(b"#[CSTR]");
    for &byte in argument {
        match byte {
            b'\\' => arguments.extend(br"\\"),
            b'\n' => arguments.extend(br"\n"),
            b'\r' => arguments.extend(br"\r"),
            byte => arguments.push(byte),
        }
    }
    arguments.push(b'\n');
}

async fn serve(mut requests: mpsc::Receiver<Request>) {
    let mut process = None;
    while let Some(Request { arguments, reply }) = requests.recv().await {
        // The caller gave up, such as when another photo was selected in the meantime.
        if reply.is_closed() {
            continue;
        }
        let result = answer(&mut process, &arguments).await;
        // Fails only if the caller gave up just now.
        let _ = reply.send(result);
    }
}

/// Leaves `process` empty if it can't be used any more.
async fn answer(process: &mut Option<Process>, arguments: &[u8]) -> Result<Answer, ExiftoolError> {
    if process
        .as_mut()
        .is_some_and(|process| !process.is_running())
    {
        *process = None;
    }
    let mut running = match process.take() {
        Some(running) => running,
        None => Process::start().map_err(ExiftoolError::Start)?,
    };
    let answer = running.run(arguments).await.map_err(ExiftoolError::Lost)?;
    *process = Some(running);
    Ok(answer)
}

/// Dropping this closes the input of `exiftool`, which then exits by itself, after finishing what it was doing.
struct Process {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    messages: BufReader<ChildStderr>,
    /// How many requests it has had. Marks which answer is which.
    count: u64,
}

impl Process {
    fn start() -> io::Result<Self> {
        let mut child = Command::new("exiftool")
            // Reads its arguments from the input, and carries on after each request.
            .args(["-stay_open", "True", "-@", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let missing = || io::Error::from(ErrorKind::BrokenPipe);
        Ok(Self {
            input: child.stdin.take().ok_or_else(missing)?,
            output: BufReader::new(child.stdout.take().ok_or_else(missing)?),
            messages: BufReader::new(child.stderr.take().ok_or_else(missing)?),
            child,
            count: 0,
        })
    }

    fn is_running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    async fn run(&mut self, arguments: &[u8]) -> io::Result<Answer> {
        self.count += 1;
        let count = self.count;
        // `exiftool` ends its output with the first marker by itself, and is told to end its messages with the second.
        let output_end = format!("{{ready{count}}}\n");
        let messages_end = format!("{{done{count} ");
        let command = format!("-echo4\n{messages_end}${{status}}}}\n-execute{count}\n");

        let send = async {
            self.input.write_all(arguments).await?;
            self.input.write_all(command.as_bytes()).await?;
            self.input.flush().await
        };
        // All at once, as `exiftool` stops to wait whenever one of the pipes is full.
        let ((), output, (messages, status)) = tokio::try_join!(
            send,
            read_output(&mut self.output, output_end.as_bytes()),
            read_messages(&mut self.messages, messages_end.as_bytes()),
        )?;
        Ok(Answer {
            output,
            messages: String::from_utf8_lossy(&messages).trim().to_owned(),
            is_ok: status == b"0",
        })
    }
}

/// Reads up to `end`, which can come straight after output that has no line break of its own.
async fn read_output(reader: &mut (impl AsyncBufRead + Unpin), end: &[u8]) -> io::Result<Vec<u8>> {
    let mut output = Vec::new();
    loop {
        read_line(reader, &mut output).await?;
        if output.ends_with(end) {
            output.truncate(output.len() - end.len());
            return Ok(output);
        }
    }
}

/// Reads up to the line that starts with `end`. Also returns the rest of that line, which is the exit status.
async fn read_messages(
    reader: &mut (impl AsyncBufRead + Unpin),
    end: &[u8],
) -> io::Result<(Vec<u8>, Vec<u8>)> {
    let mut messages = Vec::new();
    loop {
        let start = messages.len();
        read_line(reader, &mut messages).await?;
        let status = messages[start..]
            .strip_prefix(end)
            .and_then(|rest| rest.strip_suffix(b"}\n"));
        if let Some(status) = status {
            let status = status.to_owned();
            messages.truncate(start);
            return Ok((messages, status));
        }
    }
}

async fn read_line(
    reader: &mut (impl AsyncBufRead + Unpin),
    buffer: &mut Vec<u8>,
) -> io::Result<()> {
    match reader.read_until(b'\n', buffer).await? {
        0 => Err(ErrorKind::UnexpectedEof.into()),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use image::RgbImage;
    use tempfile::TempDir;
    use tokio::process::Command;

    use super::*;

    fn start() -> Exiftool {
        let (exiftool, task) = Exiftool::new();
        tokio::spawn(task);
        exiftool
    }

    fn photo(name: &str) -> (TempDir, path::PathBuf) {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join(name);
        RgbImage::new(6, 4)
            .save_with_format(&file, image::ImageFormat::Jpeg)
            .unwrap();
        (folder, file)
    }

    async fn process_id(exiftool: &Exiftool) -> String {
        // Evaluated by `exiftool` itself, which is written in Perl.
        let (_folder, file) = photo("a.jpg");
        let answer = exiftool.run(&["-p", "${FileName;$_=$$}"], &[&file]).await;
        let id = String::from_utf8(answer.unwrap().output).unwrap();
        id.trim().to_owned()
    }

    #[tokio::test]
    async fn keeps_any_name_and_value_as_they_are() {
        let (_folder, file) = photo(" -a $HOME @x\\n\n\"q'%d.jpg");
        let exiftool = start();
        let value = " a \"b\" $x \\n\né ";
        let option = format!("-ImageDescription={value}");
        let written = exiftool
            .run(&["-overwrite_original", &option], &[&file])
            .await
            .unwrap();
        assert!(written.is_ok, "{}", written.messages);

        let answer = exiftool.run(&["-b", "-ImageDescription"], &[&file]).await;
        assert_eq!(String::from_utf8(answer.unwrap().output).unwrap(), value);
    }

    #[tokio::test]
    async fn a_failure_does_not_affect_the_next_request() {
        let (folder, file) = photo("a.jpg");
        let exiftool = start();
        let missing = folder.path().join("missing.jpg");
        let answer = exiftool.run(&["-json"], &[&missing]).await.unwrap();
        assert!(!answer.is_ok);
        assert!(answer.messages.contains("not found"), "{}", answer.messages);

        let answer = exiftool.run(&["-s3", "-ImageWidth"], &[&file]).await;
        let expected = Answer {
            output: b"6\n".to_vec(),
            messages: String::new(),
            is_ok: true,
        };
        assert_eq!(answer.unwrap(), expected);
    }

    #[tokio::test]
    async fn answers_callers_that_ask_at_once() {
        let (_folder, file) = photo("a.jpg");
        let exiftool = start();
        let ask = |tag| {
            let (exiftool, file) = (exiftool.clone(), file.clone());
            async move { exiftool.run(&["-s3", tag], &[&file]).await.unwrap().output }
        };
        let (width, height, name) =
            tokio::join!(ask("-ImageWidth"), ask("-ImageHeight"), ask("-FileName"));
        assert_eq!(width, b"6\n");
        assert_eq!(height, b"4\n");
        assert_eq!(name, b"a.jpg\n");
    }

    #[tokio::test]
    async fn starts_again_after_it_stopped() {
        let exiftool = start();
        let first = process_id(&exiftool).await;
        assert_eq!(process_id(&exiftool).await, first);

        let killed = Command::new("kill").arg(&first).status().await.unwrap();
        assert!(killed.success());
        // The one request that finds it gone may fail, but not the ones after that.
        let _ = exiftool.run(&["-ver"], &[]).await;
        assert_ne!(process_id(&exiftool).await, first);
    }

    #[tokio::test]
    async fn is_closed_once_nothing_serves_it() {
        let (exiftool, task) = Exiftool::new();
        drop(task);
        let error = exiftool.run(&["-ver"], &[]).await.unwrap_err();
        assert!(matches!(error, ExiftoolError::Closed), "{error}");
    }
}
