use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::{BufWriter, Write},
    path::PathBuf,
};

use clap::ValueEnum;

use crate::{
    errors::{ParseMessage, ParseMessageCode, ParseMessageSeverity},
    impl_enum_find_accessors,
    line::{
        bridge::BridgeType,
        containment::Containment,
        edge::Edge,
        fragment::Fragment,
        gap::Gap,
        header::Header,
        jump::Jump,
        link::Link,
        ordered::OrderedGroup,
        other::{OtherLine, OtherLineCollector},
        path::Path,
        record::GfaRecord,
        segment::Segment,
        unordered::UnorderedGroup,
        walk::Walk,
    },
};

/// Sentinel in [`GfaParser::records_index`] for line numbers without a record.
const NO_RECORD: u32 = u32::MAX;

/// (sample_id, hap_index, seq_id) of a walk.
pub(crate) type WalkKey = (String, u32, String);

#[derive(Debug, Default)]
pub struct GfaParser {
    pub records: Vec<GfaRecord>,
    pub messages: Vec<ParseMessage>,
    pub tag_names: HashSet<String>,
    pub version: GFAVersion,
    /// Trace point spacing from the header (`TS`)
    pub trace: Option<i32>,
    /// Comments, custom lines and lines that couldn't be parsed. [`GfaParser::write_to_file`] writes
    /// them back as they were.
    pub other_lines: Vec<OtherLine>,

    /// The text of every line that looked like a record but couldn't be parsed. Unlike
    /// [`GfaParser::other_lines`], these are always kept.
    pub unreadable_lines: Vec<String>,

    namespace: HashMap<String, u32>,
    path_namespace: HashMap<String, u32>,
    /// line number -> index into `records` ([`NO_RECORD`] if the line has no record).
    /// Line numbers are dense (file lines, then ghosts/added records), so a `Vec` beats a map.
    records_index: Vec<u32>,
    namespace_index: HashMap<String, usize>,
    path_index: HashMap<String, usize>,
    /// (start, end, line_no) of every walk with a known range, used to find overlapping walks.
    pub(crate) walk_ranges: HashMap<WalkKey, Vec<(u32, u32, usize)>>,
    max_lines: usize,
    /// IDs of every group in the file being parsed, as groups can be used before they're defined.
    pub(crate) declared_groups: HashSet<String>,
}

impl GfaParser {
    /// Creates a new GFA parser
    pub fn new() -> Self {
        Self::default()
    }

    /// Parses the GFA file at the given path with [`ParseOptions`].
    ///
    /// The parsed records are stored in [`GfaParser::records`], and any errors encountered during parsing
    /// are stored in [`GfaParser::messages`].
    /// If any fatal errors are encountered, they are cloned and returned as a [`Err`].
    ///
    /// Example:
    /// ```
    /// use parfait_gfa::gfa::{GfaParser, ParseOptions};
    ///
    /// let mut parser = GfaParser::new();
    /// let result = parser.parse("path/to/file.gfa", &ParseOptions::default());
    ///
    /// match result {
    ///   Ok(_) => println!("Parsed successfully"),
    ///   Err(errors) => println!("Failed to parse file"),
    /// }
    /// ```
    pub fn parse(
        &mut self,
        path: impl Into<PathBuf>,
        options: &ParseOptions,
    ) -> Result<(), Vec<ParseMessage>> {
        let path_buf = path.into();

        // dont run on a directory
        if path_buf.is_dir() {
            self.messages.push(ParseMessage::new(
                0,
                ParseMessageCode::DirectoryError,
                path_buf.to_string_lossy().to_string(),
            ));
            return Err(self.messages.clone());
        }

        // read the whole file into one buffer and borrow lines from it,
        // rather than allocating a String per line
        let data = match std::fs::read(&path_buf) {
            Ok(d) => d,
            Err(_) => {
                self.messages.push(ParseMessage::new(
                    0,
                    ParseMessageCode::IOError,
                    path_buf.to_string_lossy().to_string(),
                ));
                return Err(self.messages.clone());
            }
        };

        let data = data.strip_suffix(b"\n").unwrap_or(&data);
        let mut raw_lines: Vec<(usize, &str)> = Vec::new();
        let mut line_count = 0;

        if !data.is_empty() {
            for (i, line) in data.split(|&b| b == b'\n').enumerate() {
                let line_no = i + 1;
                line_count = line_no;
                let line = line.strip_suffix(b"\r").unwrap_or(line);

                match std::str::from_utf8(line) {
                    Ok(l) => raw_lines.push((line_no, l)),
                    Err(_) => self.messages.push(ParseMessage::new(
                        line_no,
                        ParseMessageCode::IOError,
                        "(unable to read line)".into(),
                    )),
                }
            }
        }

        self.max_lines = line_count;

        self.records.reserve(raw_lines.len());
        self.records_index.reserve(line_count + 1);
        self.namespace_index.reserve(raw_lines.len());

        self.version = detect_version(&raw_lines);

        // pass 0: parse headers
        // pass 1: parse segments
        // pass 2: parse bridges (links/containments/jumps/gaps/edges/fragments)
        // pass 3: parse trails (paths/walks/groups)

        for pass in 0..4 {
            if pass == 3 {
                self.declared_groups = raw_lines
                    .iter()
                    .filter(|(_, line)| matches!(line.as_bytes(), [b'O' | b'U', b'\t', ..]))
                    .filter_map(|(_, line)| line.split('\t').nth(1))
                    .map(str::to_owned)
                    .collect();
            }

            for &(idx, line) in &raw_lines {
                if matches!(line.as_bytes(), [] | [b'#', ..]) {
                    continue;
                }

                let tag = line.as_bytes()[0];

                match pass {
                    0 if tag != b'H' => continue,
                    1 if tag != b'S' => continue,
                    2 if (!(tag == b'L'
                        || tag == b'J'
                        || tag == b'C'
                        || tag == b'F'
                        || tag == b'E'
                        || tag == b'G')) =>
                    {
                        continue;
                    }
                    3 if (!(tag == b'P' || tag == b'W' || tag == b'O' || tag == b'U')) => {
                        continue;
                    }
                    _ => {}
                }

                // ensure second byte is actually a tab
                if line.len() < 2 || line.as_bytes()[1] != b'\t' {
                    self.messages.push(ParseMessage::new(
                        idx,
                        ParseMessageCode::InvalidLine,
                        line.to_owned(),
                    ));

                    continue;
                }

                // TODO: add current_line_no to GfaParser state so that we don't have to pass it around
                // or figure out a better way to handle error line numbers/context
                // my implementation is bad and ugly but it will take forever to refactor properly

                let (parsed_line, errs) = GfaRecord::parse_line((self, line, idx, options));

                if parsed_line.is_none() {
                    self.unreadable_lines.push(line.to_owned());
                }

                self.push_record_and_update_index(parsed_line);

                self.messages.extend(errs);
            }
        }

        if options.store_sequences {
            let mut other_lines = OtherLineCollector::default();
            for &(line_no, line) in &raw_lines {
                match self.find_record(line_no) {
                    Some(record) => other_lines.record(line_no, record.section()),
                    None => other_lines.keep(line),
                }
            }
            self.other_lines = other_lines.finish();
        }

        self.declared_groups.clear();
        self.check_groups();

        let has_version_tag = raw_lines
            .iter()
            .any(|(_, line)| declared_version(line).is_some());

        match self.header().map(|h| (h.line_no, h.raw.clone())) {
            Some((line_no, raw)) => {
                if !has_version_tag {
                    self.messages.push(ParseMessage::new(
                        line_no,
                        ParseMessageCode::MissingVersionTag,
                        raw.clone(),
                    ));
                }

                if line_no != 1 {
                    self.messages.push(ParseMessage::new(
                        line_no,
                        ParseMessageCode::HeaderNotOnFirstLine,
                        raw,
                    ));
                }
            }
            None => {
                self.messages.push(ParseMessage::new(
                    0,
                    ParseMessageCode::MissingHeader,
                    path_buf.to_string_lossy().to_string(),
                ));
            }
        }

        self.add_info_errors();

        if self
            .messages
            .iter()
            .any(|e| e.severity() == ParseMessageSeverity::Fatal)
        {
            Err(self
                .messages
                .iter()
                .filter(|e| e.severity() == ParseMessageSeverity::Fatal)
                .cloned()
                .collect())
        } else {
            Ok(())
        }
    }

    /// The line for a record in a file of the given version. v2 records in a v1 file (or the other
    /// way round) are left as they are, unless the whole file is being converted.
    fn raw_line(&self, record: &GfaRecord, version: &GFAVersion) -> String {
        let is_converting = (*version == GFAVersion::V2) != (self.version == GFAVersion::V2);

        match record {
            GfaRecord::Edge(_)
            | GfaRecord::Gap(_)
            | GfaRecord::Fragment(_)
            | GfaRecord::OrderedGroup(_)
            | GfaRecord::UnorderedGroup(_)
                if !is_converting =>
            {
                record.to_raw_line(GFAVersion::V2, self)
            }
            _ => record.to_raw_line(version.clone(), self),
        }
    }

    /// Serialises the GFA records to a file, along with [`GfaParser::other_lines`]. Ghosts are left
    /// out, as they were never in it.
    ///
    /// Records are only converted when `version` is a different major version to [`GfaParser::version`].
    pub fn write_to_file(&self, path: &str, version: GFAVersion) -> Result<(), std::io::Error> {
        let mut file = BufWriter::with_capacity(1 << 20, File::create(path)?);

        // other lines go above the same record as before, or if it's gone, where its section starts
        let mut above_record: HashMap<usize, Vec<&str>> = HashMap::new();
        let mut above_section: [Vec<&str>; OtherLine::END + 1] = Default::default();
        for line in &self.other_lines {
            match line.above.filter(|&n| self.record_idx(n).is_some()) {
                Some(n) => above_record.entry(n).or_default().push(&line.text),
                None => above_section[line.section].push(&line.text),
            }
        }

        for (section, section_lines) in above_section.iter().enumerate() {
            for line in section_lines {
                writeln!(file, "{line}")?;
            }

            let records = self
                .records
                .iter()
                .filter(|r| r.section() == section && !r.is_ghost());
            for record in records {
                for line in above_record.get(&record.line_no()).into_iter().flatten() {
                    writeln!(file, "{line}")?;
                }

                let line = self.raw_line(record, &version);
                if !line.is_empty() {
                    writeln!(file, "{line}")?;
                }
            }
        }

        file.flush()
    }

    /// Parses a raw GFA line and adds it to [`GfaParser::records`]. Returns the line number
    /// on Ok() or a `Vec` of errors if the line could not be parsed.
    ///
    /// Example:
    /// ```
    /// use parfait_gfa::gfa::{GfaParser, ParseOptions};
    ///
    /// let mut parser = GfaParser::new();
    /// let result = parser.add_line("S\ts1\tATCG", &ParseOptions::default());
    ///
    /// match result {
    ///     Ok(line_no) => println!("Added line at {}", line_no),
    ///     Err(errors) => println!("Failed to add line"),
    /// }
    /// ```
    pub fn add_line(
        &mut self,
        line: &str,
        options: &ParseOptions,
    ) -> Result<usize, Vec<ParseMessage>> {
        let line_no: usize = self.get_available_line_no();

        let (parsed_line, errs) = GfaRecord::parse_line((self, line, line_no, options));

        if parsed_line.is_none() {
            return Err(errs);
        } else {
            self.messages.extend(errs);
        }

        self.push_record_and_update_index(parsed_line);

        Ok(line_no)
    }

    /// Adds a clone of the GFA record to [`GfaParser::records`].
    /// Returns the line number on Ok() or a `Vec` of errors if the record could not be parsed.
    ///
    /// <div class="warning">
    /// To modify the record after it has been added,
    /// use any of the "find_mut_" methods with the line number returned from this method to
    /// obtain a mutable reference to the new record.
    /// </div>
    ///
    /// Example:
    /// ```
    /// use parfait_gfa::gfa::{GfaParser, ParseOptions};
    /// use parfait_gfa::line::segment::Segment;
    /// use parfait_gfa::line::record::GfaRecord;
    ///
    /// let mut parser = GfaParser::new();
    ///
    /// let new_segment = Segment {
    ///     name: "s1".into(),
    ///     sequence: "ATCG".into(),
    ///     length: Some(4),
    ///     ..Segment::default()
    /// };
    ///
    /// let result = parser.add_record(GfaRecord::Segment(new_segment), &ParseOptions::default());
    ///
    /// match result {
    ///     Ok(line_no) => println!("Added record at {}", line_no),
    ///     Err(errors) => println!("Failed to add record"),
    /// }
    /// ```
    pub fn add_record(
        &mut self,
        draft: GfaRecord,
        options: &ParseOptions,
    ) -> Result<usize, Vec<ParseMessage>> {
        let version = match self.version {
            GFAVersion::Unknown => GFAVersion::V2, // v2 preserves the most info
            _ => self.version.clone(),
        };

        let line = self.raw_line(&draft, &version);
        self.add_line(&line, options)
    }

    /// Adds a record exactly as it is, without correcting any mistakes. This will return an error if
    /// the record would have to change, such as when its name is invalid or already taken.
    ///
    /// Records are added by writing them as a line of GFA and parsing that line. The parser corrects
    /// mistakes instead of failing (e.g. if there's already a segment called `a`, a second one
    /// becomes `a_1`). This can be helpful when opening a file, but when saving one, it means that
    /// some of the file's data will change silently.
    ///
    /// The changed record isn't removed, so avoid writing the file after an error.
    pub fn add_record_exact(
        &mut self,
        record: GfaRecord,
        options: &ParseOptions,
    ) -> Result<usize, Vec<ParseMessage>> {
        let line_before = self.raw_line(&record, &self.version);
        let changed =
            |line: String| vec![ParseMessage::new(0, ParseMessageCode::InvalidLine, line)];

        // a line break in a value would split the record over two lines of the file
        if line_before.contains(['\n', '\r']) {
            return Err(changed(line_before));
        }

        let message_count = self.messages.len();
        let line_no = self.add_line(&line_before, options)?;
        let line_after = self
            .find_record(line_no)
            .map(|r| self.raw_line(r, &self.version));

        if line_after.as_ref() == Some(&line_before) {
            return Ok(line_no);
        }

        // the parser reports most of what it changes
        let messages = self.messages.split_off(message_count);
        Err(if messages.is_empty() {
            changed(line_before)
        } else {
            messages
        })
    }

    /// Returns the total length of all segments in the GFA file.
    ///
    /// Segment lengths are determined with the priority:
    /// 1. Length column (V2 only)
    /// 2. LN tag
    /// 3. Sequence length (if not `*`)
    ///
    /// All ghost segments have a length of 0.
    pub fn get_length(&self) -> u64 {
        self.segments().map(|s| s.get_length() as u64).sum()
    }

    /// Returns the first [`Header`] record, if any.
    pub fn header(&self) -> Option<&Header> {
        self.records.iter().find_map(GfaRecord::as_header)
    }

    /// Finds a bridge of one of `kinds` that connects the step `from` -> `to`, where
    /// `from` and `to` are indices into [`GfaParser::records`] of two segments.
    ///
    /// A bridge `A+ -> B+` also connects `B- -> A-` (its reverse complement), so both
    /// directions are checked.
    pub(crate) fn find_step_bridge(
        &self,
        from: usize,
        from_orientation: bool,
        to: usize,
        to_orientation: bool,
        kinds: &[BridgeType],
    ) -> Option<&GfaRecord> {
        let from_seg = self.records.get(from)?.as_segment()?;
        let to_seg = self.records.get(to)?.as_segment()?;

        self.find_bridge(
            from_seg,
            from_orientation,
            &to_seg.name,
            to_orientation,
            kinds,
        )
        .or_else(|| {
            self.find_bridge(
                to_seg,
                !to_orientation,
                &from_seg.name,
                !from_orientation,
                kinds,
            )
        })
    }

    /// Finds an outgoing bridge of one of `kinds` that goes exactly from `from` to the segment named `to`
    /// in the given orientations. Reverse complements are not considered; see [`GfaParser::find_step_bridge`].
    pub(crate) fn find_bridge(
        &self,
        from: &Segment,
        from_orientation: bool,
        to: &str,
        to_orientation: bool,
        kinds: &[BridgeType],
    ) -> Option<&GfaRecord> {
        kinds
            .iter()
            .flat_map(|kind| match kind {
                BridgeType::Link => from.outgoing_links.as_slice(),
                BridgeType::Jump => from.outgoing_jumps.as_slice(),
                BridgeType::Edge => from.outgoing_edges.as_slice(),
                BridgeType::Gap => from.outgoing_gaps.as_slice(),
                BridgeType::Containment => &[],
            })
            .filter_map(|&line_no| self.find_record(line_no))
            .find(|bridge| {
                let (bridge_to, bridge_from_orientation, bridge_to_orientation) = match bridge {
                    GfaRecord::Link(l) => (&l.to_segment, l.from_orientation, l.to_orientation),
                    GfaRecord::Jump(j) => (&j.to_segment, j.from_orientation, j.to_orientation),
                    GfaRecord::Edge(e) => (&e.to.reference, e.from.direction, e.to.direction),
                    GfaRecord::Gap(g) => (&g.to.reference, g.from.direction, g.to.direction),
                    _ => return false,
                };

                bridge_from_orientation == from_orientation
                    && bridge_to_orientation == to_orientation
                    && bridge_to == to
            })
    }

    /// Creates a new segment marked as a ghost.
    pub fn create_ghost_segment(&mut self, segment_name: String) -> &Segment {
        let mut new_seg = Segment::default();

        let line_no = self.get_available_line_no();
        let reference = self.ensure_name_unique(line_no, segment_name);

        new_seg.line_no = line_no;
        new_seg.name = reference;
        new_seg.tags.add_flag("ghost");

        self.push_record_and_update_index(Some(GfaRecord::Segment(new_seg)));

        self.records.last().and_then(GfaRecord::as_segment).unwrap()
    }

    /// Whether the record at an index of [`GfaParser::records`] is a ghost.
    pub(crate) fn is_ghost(&self, idx: usize) -> bool {
        self.records[idx].is_ghost()
    }

    /// Creates a new link marked as a ghost, registered on the segments it connects.
    pub fn create_ghost_link(
        &mut self,
        from_segment: String,
        from_orientation: bool,
        to_segment: String,
        to_orientation: bool,
        overlap: String,
    ) -> &Link {
        let line_no = self.get_available_line_no();

        if let Some(from) = self.find_segment_with_name(&from_segment) {
            from.outgoing_links.push(line_no);
        }

        if let Some(to) = self.find_segment_with_name(&to_segment) {
            to.incoming_links.push(line_no);
        }

        let mut new_link = Link {
            line_no,
            from_segment,
            from_orientation,
            to_segment,
            to_orientation,
            overlap,
            ..Link::default()
        };
        new_link.tags.add_flag("ghost");

        self.push_record_and_update_index(Some(GfaRecord::Link(new_link)));

        self.records.last().and_then(GfaRecord::as_link).unwrap()
    }

    /// Returns a unique name that is guaranteed not to collide with existing names.
    /// Calling this will add that name to the namespace.
    pub fn ensure_name_unique(&mut self, line_no: usize, name: String) -> String {
        make_name_unique(&mut self.namespace, &mut self.messages, line_no, name)
    }

    /// The same as [`GfaParser::ensure_name_unique`], but for paths. Nothing refers to a path by its
    /// name, so they can share names with other records.
    pub(crate) fn ensure_path_name_unique(&mut self, line_no: usize, name: String) -> String {
        make_name_unique(&mut self.path_namespace, &mut self.messages, line_no, name)
    }

    /// Checks if a name is in the namespace.
    pub fn is_name_in_namespace(&self, name: &str) -> bool {
        self.namespace.contains_key(name)
    }

    /// Returns a count of dead-ends and all segments that are dead ends in the graph.
    /// NB: Isolated segments have two dead ends, hence the count may not always
    /// be equal to the length of the returned [`Vec<Segment>`]
    pub fn find_dead_ends(&mut self) -> (u32, Vec<&mut Segment>) {
        let mut dead_ends = 0;

        let segments: Vec<&mut Segment> = self
            .records
            .iter_mut()
            .filter_map(GfaRecord::as_mut_segment)
            .filter(|s| {
                let prev_dead_ends = dead_ends;

                if s.get_outgoing_bridges().is_empty() {
                    dead_ends += 1;
                }

                if s.get_incoming_bridges().is_empty() {
                    dead_ends += 1;
                }

                prev_dead_ends != dead_ends
            })
            .collect();

        (dead_ends, segments)
    }

    /// Finds all segments with no bridge connections
    pub fn find_isolated_segments(&mut self) -> Vec<&mut Segment> {
        self.records
            .iter_mut()
            .filter_map(GfaRecord::as_mut_segment)
            .filter(|s| s.get_outgoing_bridges().is_empty() && s.get_incoming_bridges().is_empty())
            .collect()
    }
}

/// Adds `name` to `namespace`, with a number after it if it's already there.
fn make_name_unique(
    namespace: &mut HashMap<String, u32>,
    messages: &mut Vec<ParseMessage>,
    line_no: usize,
    name: String,
) -> String {
    let Some(mut occurrence) = namespace.get(&name).copied() else {
        namespace.insert(name.clone(), 0);
        return name;
    };

    messages.push(ParseMessage::new(
        line_no,
        ParseMessageCode::NamespaceCollision,
        name.clone(),
    ));

    let new_name = loop {
        occurrence += 1;
        let new_name = format!("{name}_{occurrence}");
        if !namespace.contains_key(&new_name) {
            break new_name;
        }
    };

    namespace.insert(name, occurrence);
    namespace.insert(new_name.clone(), 0);
    new_name
}

/// Private helpers for GfaParser.
impl GfaParser {
    fn push_record_and_update_index(&mut self, parsed_line: Option<GfaRecord>) {
        if let Some(record) = parsed_line {
            // add to name index
            match &record {
                GfaRecord::Segment(s) => {
                    self.namespace_index
                        .insert(s.name.clone(), self.records.len());
                }
                GfaRecord::Path(p) => {
                    self.path_index.insert(p.name.clone(), self.records.len());
                }
                GfaRecord::Edge(Edge { id: Some(name), .. })
                | GfaRecord::Gap(Gap { id: Some(name), .. })
                | GfaRecord::UnorderedGroup(UnorderedGroup {
                    name: Some(name), ..
                })
                | GfaRecord::OrderedGroup(OrderedGroup {
                    name: Some(name), ..
                }) => {
                    self.namespace_index
                        .insert(name.clone(), self.records.len());
                }
                _ => {}
            }

            let line_no = record.line_no();
            if line_no >= self.records_index.len() {
                self.records_index.resize(line_no + 1, NO_RECORD);
            }
            self.records_index[line_no] = self.records.len() as u32;

            self.records.push(record);
        }
    }

    /// Index into [`GfaParser::records`] of the record on line `line_no`.
    #[inline]
    pub(crate) fn record_idx(&self, line_no: usize) -> Option<usize> {
        match self.records_index.get(line_no) {
            Some(&idx) if idx != NO_RECORD => Some(idx as usize),
            _ => None,
        }
    }

    /// Index into [`GfaParser::records`] of the segment called `name`.
    #[inline]
    pub(crate) fn segment_idx_with_name(&self, name: &str) -> Option<usize> {
        let idx = *self.namespace_index.get(name)?;
        self.records[idx].as_segment().map(|_| idx)
    }

    fn get_available_line_no(&mut self) -> usize {
        self.max_lines += 1;
        self.max_lines
    }

    /// Reports unordered groups inside ordered groups, and groups that contain themselves.
    fn check_groups(&mut self) {
        // indices of the groups inside each group
        let mut groups: Vec<usize> = Vec::new();
        let mut children: HashMap<usize, Vec<usize>> = HashMap::new();
        let mut messages = Vec::new();

        for (idx, record) in self.records.iter().enumerate() {
            let names: Vec<&str> = match record {
                GfaRecord::OrderedGroup(g) => {
                    g.members.iter().map(|m| m.reference.as_str()).collect()
                }
                GfaRecord::UnorderedGroup(g) => g.members.iter().map(String::as_str).collect(),
                _ => continue,
            };

            groups.push(idx);

            for name in names {
                let Some(&member) = self.namespace_index.get(name) else {
                    continue;
                };
                let is_unordered = matches!(self.records[member], GfaRecord::UnorderedGroup(_));

                if is_unordered && matches!(record, GfaRecord::OrderedGroup(_)) {
                    messages.push(ParseMessage::new(
                        record.line_no(),
                        ParseMessageCode::InvalidGroupMember,
                        name.to_owned(),
                    ));
                }

                if is_unordered || matches!(self.records[member], GfaRecord::OrderedGroup(_)) {
                    children.entry(idx).or_default().push(member);
                }
            }
        }

        // depth-first search; meeting a group that's still open means that it contains itself
        let mut is_open: HashMap<usize, bool> = HashMap::new();
        for group in groups {
            let mut stack = vec![(group, false)];
            while let Some((idx, is_done)) = stack.pop() {
                if is_done {
                    is_open.insert(idx, false);
                    continue;
                }

                match is_open.get(&idx) {
                    Some(true) => {
                        messages.push(ParseMessage::new(
                            self.records[idx].line_no(),
                            ParseMessageCode::GroupCycle,
                            String::new(),
                        ));
                        continue;
                    }
                    Some(false) => continue,
                    None => {}
                }

                is_open.insert(idx, true);
                stack.push((idx, true));
                stack.extend(
                    children
                        .get(&idx)
                        .into_iter()
                        .flatten()
                        .map(|&c| (c, false)),
                );
            }
        }

        self.messages.extend(messages);
    }

    fn add_info_errors(&mut self) {
        let isolated_segments = self
            .find_isolated_segments()
            .into_iter()
            .map(|s| (s.line_no, s.name.clone()))
            .collect::<Vec<_>>();

        for pair in isolated_segments {
            self.messages.push(ParseMessage::new(
                pair.0,
                ParseMessageCode::IsolatedSegment,
                pair.1,
            ));
        }

        let dead_end_segments = self
            .find_dead_ends()
            .1
            .into_iter()
            .map(|s| (s.line_no, s.name.clone()))
            .collect::<Vec<_>>();

        for pair in dead_end_segments {
            self.messages.push(ParseMessage::new(
                pair.0,
                ParseMessageCode::DeadEndTip,
                pair.1,
            ));
        }
    }
}

/// Iterators over GFA record types.
impl GfaParser {
    pub fn headers(&self) -> impl Iterator<Item = &Header> {
        self.records.iter().filter_map(GfaRecord::as_header)
    }

    pub fn segments(&self) -> impl Iterator<Item = &Segment> {
        self.records.iter().filter_map(GfaRecord::as_segment)
    }

    pub fn links(&self) -> impl Iterator<Item = &Link> {
        self.records.iter().filter_map(GfaRecord::as_link)
    }

    pub fn containments(&self) -> impl Iterator<Item = &Containment> {
        self.records.iter().filter_map(GfaRecord::as_containment)
    }

    pub fn paths(&self) -> impl Iterator<Item = &Path> {
        self.records.iter().filter_map(GfaRecord::as_path)
    }

    pub fn walks(&self) -> impl Iterator<Item = &Walk> {
        self.records.iter().filter_map(GfaRecord::as_walk)
    }

    pub fn jumps(&self) -> impl Iterator<Item = &Jump> {
        self.records.iter().filter_map(GfaRecord::as_jump)
    }

    pub fn fragments(&self) -> impl Iterator<Item = &Fragment> {
        self.records.iter().filter_map(GfaRecord::as_fragment)
    }

    pub fn edges(&self) -> impl Iterator<Item = &Edge> {
        self.records.iter().filter_map(GfaRecord::as_edge)
    }

    pub fn gaps(&self) -> impl Iterator<Item = &Gap> {
        self.records.iter().filter_map(GfaRecord::as_gap)
    }

    pub fn unordered_groups(&self) -> impl Iterator<Item = &UnorderedGroup> {
        self.records
            .iter()
            .filter_map(GfaRecord::as_unordered_group)
    }

    pub fn ordered_groups(&self) -> impl Iterator<Item = &OrderedGroup> {
        self.records.iter().filter_map(GfaRecord::as_ordered_group)
    }

    pub fn headers_mut(&mut self) -> impl Iterator<Item = &mut Header> {
        self.records.iter_mut().filter_map(GfaRecord::as_mut_header)
    }

    pub fn segments_mut(&mut self) -> impl Iterator<Item = &mut Segment> {
        self.records
            .iter_mut()
            .filter_map(GfaRecord::as_mut_segment)
    }

    pub fn links_mut(&mut self) -> impl Iterator<Item = &mut Link> {
        self.records.iter_mut().filter_map(GfaRecord::as_mut_link)
    }

    pub fn containments_mut(&mut self) -> impl Iterator<Item = &mut Containment> {
        self.records
            .iter_mut()
            .filter_map(GfaRecord::as_mut_containment)
    }

    pub fn paths_mut(&mut self) -> impl Iterator<Item = &mut Path> {
        self.records.iter_mut().filter_map(GfaRecord::as_mut_path)
    }

    pub fn walks_mut(&mut self) -> impl Iterator<Item = &mut Walk> {
        self.records.iter_mut().filter_map(GfaRecord::as_mut_walk)
    }

    pub fn jumps_mut(&mut self) -> impl Iterator<Item = &mut Jump> {
        self.records.iter_mut().filter_map(GfaRecord::as_mut_jump)
    }

    pub fn fragments_mut(&mut self) -> impl Iterator<Item = &mut Fragment> {
        self.records
            .iter_mut()
            .filter_map(GfaRecord::as_mut_fragment)
    }

    pub fn edges_mut(&mut self) -> impl Iterator<Item = &mut Edge> {
        self.records.iter_mut().filter_map(GfaRecord::as_mut_edge)
    }

    pub fn gaps_mut(&mut self) -> impl Iterator<Item = &mut Gap> {
        self.records.iter_mut().filter_map(GfaRecord::as_mut_gap)
    }

    pub fn unordered_groups_mut(&mut self) -> impl Iterator<Item = &mut UnorderedGroup> {
        self.records
            .iter_mut()
            .filter_map(GfaRecord::as_mut_unordered_group)
    }

    pub fn ordered_groups_mut(&mut self) -> impl Iterator<Item = &mut OrderedGroup> {
        self.records
            .iter_mut()
            .filter_map(GfaRecord::as_mut_ordered_group)
    }
}

impl_enum_find_accessors! {
    for GfaParser;

    header  => Header,
    segment => Segment,
    link    => Link,
    path    => Path,
    containment => Containment,
    walk    => Walk,
    jump    => Jump,
    fragment => Fragment,
    edge    => Edge,
    gap     => Gap,
    unordered_group => UnorderedGroup,
    ordered_group => OrderedGroup,
}

impl GfaParser {
    pub fn find_record(&self, line_no: usize) -> Option<&GfaRecord> {
        self.records.get(self.record_idx(line_no)?)
    }

    pub fn find_record_mut(&mut self, line_no: usize) -> Option<&mut GfaRecord> {
        let idx = self.record_idx(line_no)?;
        self.records.get_mut(idx)
    }

    pub fn find_segment_with_name(&mut self, name: &str) -> Option<&mut Segment> {
        let idx = self.namespace_index.get(name);
        self.records
            .get_mut(*idx?)
            .and_then(GfaRecord::as_mut_segment)
    }

    pub fn find_path_with_name(&mut self, name: &str) -> Option<&mut Path> {
        let idx = self.path_index.get(name);
        self.records.get_mut(*idx?).and_then(GfaRecord::as_mut_path)
    }

    pub fn find_unordered_group_with_name(&mut self, name: &str) -> Option<&mut UnorderedGroup> {
        let idx = self.namespace_index.get(name);
        self.records
            .get_mut(*idx?)
            .and_then(GfaRecord::as_mut_unordered_group)
    }

    pub fn find_ordered_group_with_name(&mut self, name: &str) -> Option<&mut OrderedGroup> {
        let idx = self.namespace_index.get(name);
        self.records
            .get_mut(*idx?)
            .and_then(GfaRecord::as_mut_ordered_group)
    }

    /// Get the associated line number of a record by its name
    pub fn find_line_no_with_name(&self, name: &str) -> Option<i32> {
        let idx = self.namespace_index.get(name)?;
        self.records.get(*idx).map(|r| r.line_no() as i32)
    }
}

/// Behaviour when a referenced segment does not exist in [GfaParser::records].
#[derive(Debug, Default, PartialEq, Eq, Clone, ValueEnum)]
pub enum MissingSegmentOptions {
    /// Create a ghost segment to satisfy the path step. A ghost segment is just a segment with a 0 length and a `ghost` tag.
    #[default]
    CreateGhost,
    /// Hard skip any bridge (link/jump/containment/edge) but only skip the path/walk/group step that references the missing segment.
    SoftSkip,
    /// Skip any line that references the missing segment.
    HardSkip,
    /// Continue parsing the line.
    Ignore,
}

impl std::fmt::Display for MissingSegmentOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MissingSegmentOptions::CreateGhost => write!(f, "create-ghost"),
            MissingSegmentOptions::SoftSkip => write!(f, "soft-skip"),
            MissingSegmentOptions::HardSkip => write!(f, "hard-skip"),
            MissingSegmentOptions::Ignore => write!(f, "ignore"),
        }
    }
}

/// Behaviour when a referenced bridge (including implicit references, such as a link between two path steps) does not exist in [GfaParser::records].
#[derive(Debug, Default, PartialEq, Eq, Clone, ValueEnum)]
pub enum MissingBridgeOptions {
    /// Create a ghost link to satisfy the path step, if both of its segments are in the file.
    #[default]
    CreateGhostLink,
    /// Skip the path/walk/group entirely.
    HardSkip,
    /// Continue parsing the line.
    Ignore,
}

impl std::fmt::Display for MissingBridgeOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MissingBridgeOptions::CreateGhostLink => write!(f, "create-ghost-link"),
            MissingBridgeOptions::HardSkip => write!(f, "hard-skip"),
            MissingBridgeOptions::Ignore => write!(f, "ignore"),
        }
    }
}

/// Options that can be passed to [GfaParser::parse]
/// to customise parsing behavior.
#[derive(Debug)]
pub struct ParseOptions {
    /// Skips checking if a sequence contains invalid characters, speeding up parsing of large GFA files.
    pub skip_invalid_sequence_test: bool,
    /// Store the raw lines of the GFA file in each record.
    /// This is only useful for debugging/error reporting.
    pub store_raw_lines: bool,
    /// Store segment sequences and [`GfaParser::other_lines`] in memory, so that the file can be
    /// written back. When [false], sequences will
    /// be replaced with `*` and an `LN` tag will be added if one does not exist.
    pub store_sequences: bool,
    /// When [true], if the path overlap column is omitted, the parser will use
    /// the overlaps from the links between each pair of segments in the path.
    /// This is only during validation and the derived overlaps are not exported.
    pub substitute_path_overlaps: bool,
    pub handle_missing_segment: MissingSegmentOptions,
    pub handle_missing_bridge: MissingBridgeOptions,
    /// Ignore errors produced when an implicit link can be used to satisfy
    /// a path step.
    ///
    /// Example: a path references a non-existent `-/-` link but a `+/+` link exists.
    pub allow_implicit_links: bool,
}

impl Default for ParseOptions {
    fn default() -> Self {
        Self {
            skip_invalid_sequence_test: false,
            store_raw_lines: false,
            store_sequences: true,
            substitute_path_overlaps: true,
            handle_missing_segment: MissingSegmentOptions::CreateGhost,
            handle_missing_bridge: MissingBridgeOptions::CreateGhostLink,
            allow_implicit_links: true,
        }
    }
}

/// The version that a header line declares, if it is supported.
fn declared_version(line: &str) -> Option<GFAVersion> {
    if !line.starts_with("H\t") {
        return None;
    }

    let version = line.split('\t').find_map(|f| f.strip_prefix("VN:Z:"))?;
    Some(GFAVersion::from(version.to_string())).filter(|v| *v != GFAVersion::Unknown)
}

/// Finds the version of a file from its headers. The version tag is optional in v2 (and often left
/// out of v1 files), so otherwise it comes from which records there are.
fn detect_version(lines: &[(usize, &str)]) -> GFAVersion {
    if let Some(version) = lines.iter().find_map(|(_, line)| declared_version(line)) {
        return version;
    }

    let mut version = GFAVersion::V1;

    for (_, line) in lines {
        match line.as_bytes() {
            // v2 segments have a length before their sequence, which settles it for the whole file
            [b'S', b'\t', ..] => {
                let mut columns = line.split('\t').skip(2);
                let length = columns.next().unwrap_or_default();
                let sequence = columns.next().unwrap_or_default();
                let is_tag = matches!(sequence.as_bytes(), [_, _, b':', _, b':', ..]);

                if length.parse::<u32>().is_ok() && !sequence.is_empty() && !is_tag {
                    return GFAVersion::V2;
                }
                // keep looking, as walks and jumps tell the v1 versions apart
            }
            [b'J', b'\t', ..] => version = GFAVersion::V1_2,
            [b'W', b'\t', ..] if version == GFAVersion::V1 => version = GFAVersion::V1_1,
            _ => {}
        }
    }

    version
}

/// GFA file format version.
#[derive(Clone, Debug, PartialEq, Default)]
pub enum GFAVersion {
    V1,
    V1_1,
    V1_2,
    V2,
    #[default]
    Unknown,
}

impl From<String> for GFAVersion {
    fn from(val: String) -> Self {
        match val.as_str() {
            "1" | "1.0" => GFAVersion::V1,
            "1.1" => GFAVersion::V1_1,
            "1.2" => GFAVersion::V1_2,
            "2" | "2.0" => GFAVersion::V2,
            _ => GFAVersion::Unknown,
        }
    }
}

impl std::fmt::Display for GFAVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GFAVersion::V1 => write!(f, "1.0"),
            GFAVersion::V1_1 => write!(f, "1.1"),
            GFAVersion::V1_2 => write!(f, "1.2"),
            GFAVersion::V2 => write!(f, "2.0"),
            GFAVersion::Unknown => write!(f, "1.0"),
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::gfa;

    #[test]
    fn no_parse_errors() {
        let mut newgfa = gfa::GfaParser::new();
        let parse_outcome = newgfa.parse(
            "test/gfa_working.gfa",
            &gfa::ParseOptions {
                skip_invalid_sequence_test: false,
                store_raw_lines: true,
                store_sequences: true,
                substitute_path_overlaps: true,
                handle_missing_segment: gfa::MissingSegmentOptions::CreateGhost,
                handle_missing_bridge: gfa::MissingBridgeOptions::CreateGhostLink,
                allow_implicit_links: true,
            },
        );

        for error in &newgfa.messages {
            error.print_formatted_error();
        }

        assert!(
            parse_outcome.is_ok(),
            "Failed to parse GFA file: {:?}",
            newgfa.messages
        );
        assert!(
            newgfa.messages.is_empty(),
            "There should be no parse errors, but found: {:?}",
            newgfa.messages
        );
    }

    #[test]
    fn roundtrip() {
        let mut newgfa = gfa::GfaParser::new();
        let parse_outcome = newgfa.parse(
            "test/gfa_working.gfa",
            &gfa::ParseOptions {
                skip_invalid_sequence_test: false,
                store_raw_lines: false,
                store_sequences: true,
                substitute_path_overlaps: true,
                handle_missing_segment: gfa::MissingSegmentOptions::Ignore,
                handle_missing_bridge: gfa::MissingBridgeOptions::Ignore,
                allow_implicit_links: true,
            },
        );

        for error in &newgfa.messages {
            error.print_formatted_error();
        }

        newgfa
            .write_to_file("test/gfa_working_roundtrip.gfa", gfa::GFAVersion::V1_2)
            .expect("Failed to save GFA file");

        let mut newgfa2 = gfa::GfaParser::new();
        let parse_outcome2 = newgfa2.parse(
            "test/gfa_working_roundtrip.gfa",
            &gfa::ParseOptions {
                skip_invalid_sequence_test: false,
                store_raw_lines: false,
                store_sequences: true,
                substitute_path_overlaps: true,
                handle_missing_segment: gfa::MissingSegmentOptions::Ignore,
                handle_missing_bridge: gfa::MissingBridgeOptions::Ignore,
                allow_implicit_links: true,
            },
        );

        for error in &newgfa2.messages {
            error.print_formatted_error();
        }

        assert!(
            parse_outcome2.is_ok(),
            "Failed to parse GFA file: {:?}",
            newgfa2.messages
        );

        assert_eq!(
            newgfa.records.len(),
            newgfa2.records.len(),
            "Record count mismatch after roundtrip"
        );
        assert_eq!(
            newgfa.messages.len(),
            newgfa2.messages.len(),
            "Error count mismatch after roundtrip"
        );

        assert!(
            parse_outcome.is_ok(),
            "Failed to parse GFA file: {:?}",
            newgfa.messages
        );
    }
}
