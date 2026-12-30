//! The Read file tool. It goes through the file line by line and only keeps what fits into the
//! result, so files and lines can have any size.

use super::operations::{optional_positive_u64, require_string, resolve_path};
use super::MAX_TOOL_OUTPUT_BYTES;
use serde_json::{Map, Value};
use std::collections::VecDeque;
use std::io::{self, BufRead, BufReader, Read};
use std::path::Path;

pub(super) const TAIL_WITH_RANGE: &str = "Specify either tail or a range of lines, not both.";
/// The space for lines. The rest is for the path and notes.
const MAX_TEXT_BYTES: usize = MAX_TOOL_OUTPUT_BYTES - 5 * 1024;

#[derive(Clone, Copy)]
enum Wanted {
    Range { start: u64, end: Option<u64> },
    Tail(u64),
}

struct FileLine {
    bytes: Vec<u8>,
    /// The size of the line, if only its start was read.
    full_length: Option<usize>,
}

/// The lines of a file that go into the result.
#[derive(Default)]
struct Excerpt {
    lines: VecDeque<FileLine>,
    bytes: usize,
    /// The number of the first line, counting from 1.
    first: u64,
    /// How many lines the file has.
    total: u64,
}

impl Excerpt {
    fn last(&self) -> u64 {
        self.first + self.lines.len() as u64 - 1
    }

    fn push(&mut self, number: u64, line: FileLine) {
        if self.lines.is_empty() {
            self.first = number;
        }
        self.bytes += line.bytes.len();
        self.lines.push_back(line);
    }

    fn drop_first(&mut self) {
        if let Some(line) = self.lines.pop_front() {
            self.bytes -= line.bytes.len();
            self.first += 1;
        }
    }
}

pub(crate) async fn read_file(arguments: &Map<String, Value>) -> Result<String, String> {
    let path = resolve_path(require_string(arguments, "path")?)?;
    let start = optional_positive_u64(arguments, "start_line")?;
    let end = optional_positive_u64(arguments, "end_line")?;
    let wanted = match optional_positive_u64(arguments, "tail")? {
        Some(_) if start.is_some() || end.is_some() => return Err(TAIL_WITH_RANGE.to_string()),
        Some(count) => Wanted::Tail(count),
        None => {
            let start = start.unwrap_or(1);
            if let Some(end) = end.filter(|end| *end < start) {
                return Err(format!("end_line {end} is before start_line {start}."));
            }
            Wanted::Range { start, end }
        }
    };
    tokio::task::spawn_blocking(move || read_path(&path, wanted))
        .await
        .map_err(|err| format!("File read task failed: {err}"))?
}

fn read_path(path: &Path, wanted: Wanted) -> Result<String, String> {
    let name = path.display();
    let problem = |err: io::Error| format!("Failed to read {name}: {err}");
    // Opening a pipe would wait for someone to write to it.
    if !std::fs::metadata(path).map_err(problem)?.is_file() {
        return Err(format!("Not a regular file: {name}"));
    }
    let file = std::fs::File::open(path).map_err(problem)?;
    let excerpt = read_excerpt(BufReader::new(file), wanted).map_err(problem)?;
    if excerpt.total == 0 {
        return Ok(format!("File: {name}\n(empty)"));
    }
    if excerpt.lines.is_empty() {
        let start = match wanted {
            Wanted::Range { start, .. } => start,
            Wanted::Tail(_) => 1,
        };
        return Err(format!(
            "start_line {start} is after the end of {name}, which has {} lines.",
            excerpt.total
        ));
    }

    let (first, last, total) = (excerpt.first, excerpt.last(), excerpt.total);
    let mut output = format!("File: {name}\nLines {first}-{last} of {total}\n\n");
    for line in &excerpt.lines {
        output.push_str(&line_text(line).map_err(problem)?);
        output.push('\n');
    }
    match wanted {
        Wanted::Range { end, .. } if last < total && end != Some(last) => {
            output.push_str(&format!(
                "\n[More lines follow. Continue with start_line={}.]",
                last + 1
            ));
        }
        Wanted::Tail(count) if last - first + 1 < count.min(total) => {
            output.push_str(&format!(
                "\n[Earlier lines didn't fit. Read them with start_line and end_line={}.]",
                first - 1
            ));
        }
        _ => {}
    }
    Ok(output)
}

fn read_excerpt(mut reader: impl BufRead, wanted: Wanted) -> io::Result<Excerpt> {
    let mut excerpt = Excerpt::default();
    let mut is_full = false;
    let mut line = Vec::new();
    loop {
        line.clear();
        let limit = MAX_TEXT_BYTES as u64;
        let mut length = reader.by_ref().take(limit).read_until(b'\n', &mut line)?;
        if length == 0 {
            return Ok(excerpt);
        }
        let is_cut = length as u64 == limit && !line.ends_with(b"\n");
        if is_cut {
            length += reader.skip_until(b'\n')?;
        }
        excerpt.total += 1;
        let number = excerpt.total;
        if line.contains(&0) {
            return Err(io::Error::other("it is a binary file"));
        }

        let current = |line: &[u8]| FileLine {
            bytes: line.to_vec(),
            full_length: is_cut.then_some(length),
        };
        match wanted {
            Wanted::Range { start, end } => {
                if is_full || number < start || end.is_some_and(|end| number > end) {
                    continue;
                }
                is_full = !excerpt.lines.is_empty() && excerpt.bytes + line.len() > MAX_TEXT_BYTES;
                if !is_full {
                    excerpt.push(number, current(&line));
                }
            }
            Wanted::Tail(count) => {
                excerpt.push(number, current(&line));
                while excerpt.lines.len() > 1
                    && (excerpt.lines.len() as u64 > count || excerpt.bytes > MAX_TEXT_BYTES)
                {
                    excerpt.drop_first();
                }
            }
        }
    }
}

fn line_text(line: &FileLine) -> io::Result<String> {
    let full_length = line.full_length;
    let line = line.bytes.strip_suffix(b"\n").unwrap_or(&line.bytes);
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    let text = match std::str::from_utf8(line) {
        Ok(text) => text,
        // The cut can be in the middle of a character.
        Err(err) if full_length.is_some() && err.error_len().is_none() => {
            std::str::from_utf8(&line[..err.valid_up_to()]).unwrap_or_default()
        }
        Err(_) => return Err(io::Error::other("it is not UTF-8 text")),
    };
    Ok(match full_length {
        Some(length) => format!(
            "{text}… [The line is too long: {} of {length} bytes shown]",
            text.len()
        ),
        None => text.to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::NamedTempFile;

    fn file(content: impl AsRef<[u8]>) -> NamedTempFile {
        let file = NamedTempFile::new().unwrap();
        std::fs::write(&file, content).unwrap();
        file
    }

    async fn read(file: &NamedTempFile, mut options: Value) -> Result<String, String> {
        options["path"] = json!(file.path());
        let output = read_file(options.as_object().unwrap()).await;
        if let Ok(output) = &output {
            assert!(output.len() <= MAX_TOOL_OUTPUT_BYTES);
        }
        output
    }

    #[tokio::test]
    async fn the_requested_lines_are_returned() {
        let sample = file("one\ntwo\r\nthree\nfour");
        for (options, expected) in [
            (json!({}), "Lines 1-4 of 4\n\none\ntwo\nthree\nfour\n"),
            (json!({"end_line": 2}), "Lines 1-2 of 4\n\none\ntwo\n"),
            (
                json!({"start_line": 2, "end_line": 3}),
                "Lines 2-3 of 4\n\ntwo\nthree\n",
            ),
            (
                json!({"start_line": 3, "end_line": 99}),
                "Lines 3-4 of 4\n\nthree\nfour\n",
            ),
            (json!({"tail": 2}), "Lines 3-4 of 4\n\nthree\nfour\n"),
            (
                json!({"tail": 9}),
                "Lines 1-4 of 4\n\none\ntwo\nthree\nfour\n",
            ),
        ] {
            let output = read(&sample, options).await.unwrap();
            assert!(output.ends_with(expected), "{output}");
        }
        for (options, problem) in [
            (json!({"start_line": 2, "tail": 2}), TAIL_WITH_RANGE),
            (
                json!({"start_line": 3, "end_line": 2}),
                "before start_line 3",
            ),
            (json!({"start_line": 5}), "has 4 lines"),
        ] {
            let err = read(&sample, options).await.unwrap_err();
            assert!(err.contains(problem), "{err}");
        }
    }

    #[tokio::test]
    async fn only_text_is_returned() {
        assert!(read(&file(""), json!({}))
            .await
            .unwrap()
            .ends_with("(empty)"));
        let binary = read(&file(b"a\nb\0"), json!({"end_line": 1})).await;
        assert!(binary.unwrap_err().contains("binary"));
        let latin1 = read(&file(b"caf\xe9\n"), json!({})).await;
        assert!(latin1.unwrap_err().contains("UTF-8"));
        let options = json!({"path": std::env::temp_dir()});
        // Only the lines that are returned matter.
        let log = file(b"caf\xe9\nnext\n");
        for options in [json!({"start_line": 2}), json!({"tail": 1})] {
            assert!(read(&log, options).await.unwrap().ends_with("\n\nnext\n"));
        }
        let folder = read_file(options.as_object().unwrap()).await;
        assert!(folder.unwrap_err().contains("Not a regular file"));
    }

    #[tokio::test]
    async fn large_files_are_read_in_parts_that_fit() {
        let lines: Vec<String> = (1..=20_000)
            .map(|n| format!("{n} {}", "ä".repeat(n % 90)))
            .collect();
        let large = file(lines.join("\n"));
        assert!(large.path().metadata().unwrap().len() > 1024 * 1024);

        let (mut start, mut seen) = (1, Vec::new());
        loop {
            let output = read(&large, json!({"start_line": start})).await.unwrap();
            let (_, text) = output.split_once("\n\n").unwrap();
            let (text, note) = text.split_once("\n\n[").unwrap_or((text.trim_end(), ""));
            seen.extend(text.lines().map(str::to_owned));
            match note.split_once("start_line=") {
                Some((_, next)) => start = next.trim_end_matches(".]").parse().unwrap(),
                None => break,
            }
        }
        assert!(seen == lines);

        let end = read(&large, json!({"tail": 5000})).await.unwrap();
        assert!(end.contains("-20000 of 20000\n"));
        assert!(end.contains(&format!("\n{}\n\n[Earlier lines", lines.last().unwrap())));
    }

    #[tokio::test]
    async fn long_lines_are_cut_and_the_next_ones_can_be_read() {
        let long = "ä".repeat(MAX_TOOL_OUTPUT_BYTES);
        let sample = file(format!("{long}\nnext\n"));
        let output = read(&sample, json!({})).await.unwrap();
        assert!(output.contains(&format!("of {} bytes shown]", long.len() + 1)));
        assert!(output.ends_with("start_line=2.]"));
        let output = read(&sample, json!({"start_line": 2})).await.unwrap();
        assert!(output.ends_with("Lines 2-2 of 2\n\nnext\n"));
        // The long line is dropped in favor of the end of the file.
        let output = read(&sample, json!({"tail": 2})).await.unwrap();
        assert!(output.contains("Lines 2-2 of 2\n\nnext\n\n[Earlier"));
    }
}
