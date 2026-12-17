/// A line that isn't a GFA record (a comment, a custom line type, or a line that couldn't be parsed),
/// kept as it is so that it isn't lost when the file is written back.
#[derive(Debug, Clone, PartialEq)]
pub struct OtherLine {
    pub text: String,
    /// Line number of the record below this line.
    pub above: Option<usize>,
    /// [`GfaRecord::section`](crate::line::record::GfaRecord::section) of the record below this line,
    /// or [`OtherLine::END`].
    pub section: usize,
}

impl OtherLine {
    /// The section of lines at the end of the file, which have no record below them.
    pub const END: usize = 4;
}

/// Collects a file's [`OtherLine`]s as it's read from top to bottom.
#[derive(Debug, Default)]
pub struct OtherLineCollector {
    lines: Vec<OtherLine>,
    /// how many of `lines` already have the record below them
    placed: usize,
}

impl OtherLineCollector {
    /// Keeps a line. Blank lines are ignored.
    pub fn keep(&mut self, line: &str) {
        if !line.trim().is_empty() {
            self.lines.push(OtherLine {
                text: line.to_owned(),
                above: None,
                section: OtherLine::END,
            });
        }
    }

    /// Notes the next record in the file.
    pub fn record(&mut self, line_no: usize, section: usize) {
        for line in &mut self.lines[self.placed..] {
            line.above = Some(line_no);
            line.section = section;
        }
        self.placed = self.lines.len();
    }

    pub fn finish(self) -> Vec<OtherLine> {
        self.lines
    }
}
