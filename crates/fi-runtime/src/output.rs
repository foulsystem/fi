// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The output limit: what the model reads of an output saved in a file.

use std::{
    fs::File,
    io::{self, Read as _, Seek as _, SeekFrom},
    path::Path,
};

/// The size of the largest output that is sent whole.
pub(crate) const WHOLE: u64 = 8 * 1024;
/// What is sent of the start of a larger one.
const HEAD: u64 = 2 * 1024;
/// What is sent of its end.
const TAIL: u64 = WHOLE - HEAD;
/// What the line between the ends of a cut output says before the name of its file.
const LEFT_OUT: &str = " bytes left out, all of it is in ";

/// What the model reads of the output saved at `path`: all of it up to 8 KiB, else both its ends
/// around a line that names the file. Only what is sent is read.
pub(crate) fn limited(path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    let length = file.metadata()?.len();
    if length == 0 {
        return Ok("(no output)".to_owned());
    }
    if length <= WHOLE {
        return Ok(String::from_utf8_lossy(&read(&file, WHOLE)?).into_owned());
    }
    let head = read(&file, HEAD)?;
    file.seek(SeekFrom::Start(length - TAIL))?;
    let tail = read(&file, TAIL)?;
    // A cut never leaves half a character: it goes from the end of the head and from the start
    // of the tail.
    let cut = head
        .utf8_chunks()
        .last()
        .map_or(0, |chunk| chunk.invalid().len());
    let head = head.get(..head.len() - cut).unwrap_or_default();
    let cut = tail
        .iter()
        .take(3)
        .take_while(|byte| **byte & 0b1100_0000 == 0b1000_0000)
        .count();
    let tail = tail.get(cut..).unwrap_or_default();
    let sent = u64::try_from(head.len() + tail.len()).unwrap_or(u64::MAX);
    let left_out = length.saturating_sub(sent);
    let head = String::from_utf8_lossy(head);
    let newline = if head.ends_with('\n') { "" } else { "\n" };
    Ok(format!(
        "{head}{newline}[… {left_out}{LEFT_OUT}{} …]\n{}",
        path.display(),
        String::from_utf8_lossy(tail)
    ))
}

/// The file that holds all of the output of which `sent` is what was sent, if it was cut.
pub(crate) fn saved_at(sent: &str) -> Option<&Path> {
    sent.lines().find_map(|line| {
        let marker = line.strip_prefix("[… ")?.strip_suffix(" …]")?;
        marker.split_once(LEFT_OUT).map(|(_, path)| Path::new(path))
    })
}

/// At most `most` bytes of `file`, from where it is.
fn read(file: &File, most: u64) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    file.take(most).read_to_end(&mut bytes)?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use std::{
        env, fs,
        fs::File,
        path::PathBuf,
        process,
        time::{Duration, Instant},
    };

    use super::limited;

    /// A file, removed when dropped.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str, bytes: &[u8]) -> Self {
            let path = env::temp_dir().join(format!("fi-output-{}-{name}", process::id()));
            fs::write(&path, bytes).unwrap();
            Self(path)
        }

        fn marker(&self, left_out: u64) -> String {
            format!(
                "[… {left_out} bytes left out, all of it is in {} …]\n",
                self.0.display()
            )
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            drop(fs::remove_file(&self.0));
        }
    }

    #[test]
    fn an_output_of_8_kib_is_whole() {
        let written = "x".repeat(8 * 1024);
        let file = Scratch::new("whole", written.as_bytes());
        assert_eq!(limited(&file.0).unwrap(), written);
    }

    #[test]
    fn one_byte_more_is_left_out() {
        let written = format!("{}y{}", "a".repeat(2 * 1024), "z".repeat(6 * 1024));
        let file = Scratch::new("more", written.as_bytes());
        let sent = format!(
            "{}\n{}{}",
            "a".repeat(2 * 1024),
            file.marker(1),
            "z".repeat(6 * 1024)
        );
        assert_eq!(limited(&file.0).unwrap(), sent);
    }

    #[test]
    fn a_cut_leaves_no_half_character() {
        // Each `é` is two bytes, one on each side of a cut.
        let (head, tail) = ("a".repeat(2 * 1024 - 1), "z".repeat(6 * 1024 - 1));
        let written = format!("{head}é{}é{tail}", "m".repeat(5000));
        let file = Scratch::new("cut", written.as_bytes());
        let sent = format!("{head}\n{}{tail}", file.marker(5004));
        assert_eq!(limited(&file.0).unwrap(), sent);
    }

    #[test]
    fn only_the_ends_are_read() {
        let file = Scratch::new("sparse", b"");
        assert_eq!(limited(&file.0).unwrap(), "(no output)");
        File::create(&file.0)
            .unwrap()
            .set_len(1024 * 1024 * 1024)
            .unwrap();
        let start = Instant::now();
        let sent = limited(&file.0).unwrap();
        assert!(start.elapsed() < Duration::from_millis(500));
        assert!(sent.contains(&file.marker(1024 * 1024 * 1024 - 8 * 1024)));
    }
}
