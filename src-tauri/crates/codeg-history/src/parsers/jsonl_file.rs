//! A transcript file read one line at a time. What an agent writes down runs to
//! hundreds of megabytes, little of which is shown (pictures, a tool's output a
//! second time, requests), so no reader holds the file whole.

use std::fs::File;
use std::io::{BufRead, BufReader, Error, ErrorKind, Read, Result, Seek, SeekFrom, Take};
use std::path::Path;

/// A transcript as long as it was when it was opened. What is written since is
/// for the next read: every pass over the file sees the same lines, and
/// [`Self::size`] is exactly what a parse of them took in.
pub(super) struct JsonlFile {
    file: File,
    size: u64,
}

pub(super) struct Line {
    /// Where in the file it begins ([`JsonlFile::line_at`]).
    pub at: u64,
    pub text: String,
}

impl JsonlFile {
    pub fn open(path: &Path) -> Result<Self> {
        let file = File::open(path)?;
        let size = file.metadata()?.len();
        Ok(Self { file, size })
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    /// Its lines from the first on, without their ends. One that is not UTF-8 is
    /// left out, as one that is not JSON is by whoever takes them.
    pub fn lines(&mut self) -> Result<Lines<'_>> {
        self.file.seek(SeekFrom::Start(0))?;
        Ok(Lines {
            reader: BufReader::new((&mut self.file).take(self.size)),
            at: 0,
            size: self.size,
        })
    }

    /// The line that begins at `at` and is `len` bytes long, once more.
    pub fn line_at(&mut self, at: u64, len: usize) -> Result<String> {
        self.file.seek(SeekFrom::Start(at))?;
        let mut line = vec![0; len];
        self.file.read_exact(&mut line)?;
        String::from_utf8(line).map_err(|error| Error::new(ErrorKind::InvalidData, error))
    }
}

pub(super) struct Lines<'a> {
    reader: BufReader<Take<&'a mut File>>,
    /// Where the next line begins.
    at: u64,
    size: u64,
}

impl Iterator for Lines<'_> {
    type Item = Result<Line>;

    fn next(&mut self) -> Option<Self::Item> {
        while self.at < self.size {
            let at = self.at;
            let mut line = Vec::new();
            match self.reader.read_until(b'\n', &mut line) {
                Ok(read) => self.at += read as u64,
                Err(error) => {
                    self.at = self.size;
                    return Some(Err(error));
                }
            }
            if line.last() == Some(&b'\n') {
                line.pop();
            } else if self.at < self.size {
                // Cut short since it was opened: this is not all of it.
                self.at = self.size;
                return Some(Err(ErrorKind::UnexpectedEof.into()));
            }
            if let Ok(text) = String::from_utf8(line) {
                return Some(Ok(Line { at, text }));
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn texts(file: &mut JsonlFile) -> Vec<String> {
        let lines = file.lines().expect("the lines");
        lines.map(|line| line.expect("a line").text).collect()
    }

    #[test]
    fn every_pass_reads_the_file_as_it_was_opened() {
        let dir = tempfile::tempdir().expect("a directory");
        let path = dir.path().join("session.jsonl");
        std::fs::write(&path, b"one\n\xff\xfe\n\nthree\nhalf").expect("write");

        let mut file = JsonlFile::open(&path).expect("open");
        assert_eq!(texts(&mut file), ["one", "", "three", "half"]);
        let mut grown = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .expect("open to append");
        grown.write_all(b" a line\nfive\n").expect("append");
        drop(grown);
        assert_eq!(texts(&mut file), ["one", "", "three", "half"]);
        assert_eq!(file.size(), 18);

        let spans: Vec<(u64, usize)> = file
            .lines()
            .expect("the lines")
            .map(|line| line.expect("a line"))
            .map(|line| (line.at, line.text.len()))
            .collect();
        let (at, len) = spans[2];
        assert_eq!(file.line_at(at, len).expect("the line"), "three");

        let mut file = JsonlFile::open(&path).expect("open");
        assert_eq!(texts(&mut file).last().map(String::as_str), Some("five"));
    }

    #[test]
    fn a_file_cut_short_is_no_whole_read() {
        let dir = tempfile::tempdir().expect("a directory");
        let path = dir.path().join("session.jsonl");
        std::fs::write(&path, "one\ntwo\n").expect("write");

        let mut file = JsonlFile::open(&path).expect("open");
        for cut in ["one\n", "one\ntw"] {
            std::fs::write(&path, cut).expect("cut");
            let read: Vec<bool> = file
                .lines()
                .expect("the lines")
                .map(|line| line.is_ok())
                .collect();
            assert_eq!(read, [true, false], "{cut:?}");
        }
    }
}
