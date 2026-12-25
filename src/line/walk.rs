use crate::gfa::GFAVersion;
use crate::gfa::MissingBridgeOptions;
use crate::gfa::ParseOptions;
use crate::line::bridge::BridgeType;
use crate::line::path::Step;
use crate::line::record::GfaRecord;

use crate::errors::ParseMessageCode;

use crate::errors::ParseMessage;

use crate::gfa::GfaParser;
use crate::line::utils::build_gfa_line;
use crate::optional_field::TagMap;

use crate::gfa::MissingSegmentOptions;

#[derive(Debug, Clone, Default)]
pub struct Walk {
    pub line_no: usize,
    pub raw: String,
    pub tags: TagMap,

    pub sample_id: String,
    pub hap_index: u32,
    pub seq_id: String,
    pub seq_start: Option<u32>,
    pub seq_end: Option<u32>,
    pub walk: Vec<Step>,
}

pub static REQ_COLUMNS_WALK: usize = 7;

impl Walk {
    pub fn parse_line(
        (gfa, parts, raw, n, map, options): (
            &mut GfaParser,
            &[&str],
            &str,
            usize,
            &mut TagMap,
            &ParseOptions,
        ),
    ) -> (Option<Self>, Vec<ParseMessage>) {
        let mut errors = vec![];

        let sample_id = parts.get(1).unwrap_or(&"").to_string();

        let hap_index = parts
            .get(2)
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or_else(|| {
                errors.push(ParseMessage::new(
                    n,
                    ParseMessageCode::InvalidHaplotypeIndex,
                    parts.get(2).unwrap_or(&"").to_string(),
                ));
                0
            });

        let seq_id: String = parts.get(3).unwrap_or(&"").to_string();

        let mut seq_start_is_asterisk = false;
        let seq_start = parts
            .get(4)
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or_else(|| {
                if parts.get(4).expect("col count checked in record.rs") != &"*" {
                    errors.push(ParseMessage::new(
                        n,
                        ParseMessageCode::InvalidSequenceStart,
                        parts.get(4).unwrap_or(&"").to_string(),
                    ));
                }
                seq_start_is_asterisk = true;
                0
            });

        let mut seq_end_is_asterisk = false;
        let seq_end = parts
            .get(5)
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or_else(|| {
                if parts.get(5).expect("col count checked in record.rs") != &"*" {
                    errors.push(ParseMessage::new(
                        n,
                        ParseMessageCode::InvalidSequenceEnd,
                        parts.get(5).unwrap_or(&"").to_string(),
                    ));
                }
                seq_end_is_asterisk = true;
                0
            });

        if seq_start > seq_end {
            errors.push(ParseMessage::new(
                n,
                ParseMessageCode::InvalidSequenceRange,
                format!("start ({seq_start}) > end ({seq_end})"),
            ));
        }

        // records with the same sample_id, hap_index, and seq_id are allowed
        // but their seq_start and seq_end must not overlap
        let walk_key = (sample_id.clone(), hap_index, seq_id.clone());
        let has_range = !seq_start_is_asterisk && !seq_end_is_asterisk;

        if has_range && let Some(ranges) = gfa.walk_ranges.get(&walk_key) {
            for &(existing_start, existing_end, existing_line_no) in ranges {
                if seq_start <= existing_end && seq_end >= existing_start {
                    errors.push(ParseMessage::new(
                        n,
                        ParseMessageCode::OverlappingWalkRange,
                        format!(
                            "{}/{}/{} with range {}..{} overlaps with {}..{} on line {}",
                            sample_id,
                            hap_index,
                            seq_id,
                            seq_start,
                            seq_end,
                            existing_start,
                            existing_end,
                            existing_line_no
                        ),
                    ));
                }
            }
        }

        let walk_str = parts.get(6).unwrap_or(&"");
        let invalid_walk = || {
            ParseMessage::new(
                n,
                ParseMessageCode::InvalidWalk,
                walk_str.chars().take(100).collect(),
            )
        };

        let bytes = walk_str.as_bytes();
        let is_step_start = |b: &u8| *b == b'>' || *b == b'<';

        if !bytes.is_empty() && !is_step_start(&bytes[0]) {
            errors.push(invalid_walk());
            return (None, errors);
        }

        let mut walk_steps: Vec<Step> =
            Vec::with_capacity(bytes.iter().filter(|b| is_step_start(b)).count());
        // index into gfa.records of the previous step's segment (None if it is missing)
        let mut prev_segment: Option<usize> = None;
        let mut step_start = 0;

        while step_start < bytes.len() {
            let orientation = bytes[step_start] == b'>';
            let name_start = step_start + 1;
            let name_end = bytes[name_start..]
                .iter()
                .position(is_step_start)
                .map_or(bytes.len(), |p| name_start + p);

            step_start = name_end;

            let segment_name = &walk_str[name_start..name_end];

            // walk is starting a new step without a segment ID for the last step
            if segment_name.is_empty() {
                errors.push(invalid_walk());
                return (None, errors);
            }

            let segment = match gfa.segment_idx_with_name(segment_name) {
                Some(idx) => Some(idx),
                None => {
                    errors.push(ParseMessage::new(
                        n,
                        ParseMessageCode::SegmentNotFound,
                        segment_name.to_owned(),
                    ));

                    match options.handle_missing_segment {
                        MissingSegmentOptions::HardSkip => {
                            errors.push(invalid_walk());
                            return (None, errors);
                        }
                        MissingSegmentOptions::CreateGhost => {
                            gfa.create_ghost_segment(segment_name.to_owned());
                            Some(gfa.records.len() - 1)
                        }
                        MissingSegmentOptions::SoftSkip => continue,
                        MissingSegmentOptions::Ignore => None,
                    }
                }
            };

            let has_prev_step = !walk_steps.is_empty();
            let prev_orientation = walk_steps.last().is_some_and(|s| s.orientation);

            walk_steps.push(Step {
                segment_id: segment.map_or(0, |idx| gfa.records[idx].line_no() as u32),
                orientation,
            });

            let from_segment = std::mem::replace(&mut prev_segment, segment);

            if !has_prev_step {
                continue;
            }

            // a step to a segment that isn't in the file can't have a link, which has already been reported
            let has_ghost = [from_segment, segment].into_iter().flatten().any(|idx| gfa.is_ghost(idx));
            if has_ghost && options.handle_missing_bridge != MissingBridgeOptions::HardSkip {
                continue;
            }

            // check that a link (or gap) connects the last two walk steps
            let bridge = match (from_segment, segment) {
                (Some(from), Some(to)) => gfa.find_step_bridge(
                    from,
                    prev_orientation,
                    to,
                    orientation,
                    &[BridgeType::Link, BridgeType::Gap],
                ),
                _ => None,
            };

            let step_str = || {
                let prev_name = from_segment
                    .and_then(|idx| gfa.records[idx].as_segment())
                    .map_or("", |s| s.name.as_str());

                format!(
                    "{}{} -> {}{}",
                    prev_name,
                    if prev_orientation { "+" } else { "-" },
                    segment_name,
                    if orientation { "+" } else { "-" }
                )
            };

            match bridge {
                Some(GfaRecord::Link(link)) => {
                    // if the link overlap is 0M, let it slide
                    if link.overlap != "0M" {
                        errors.push(ParseMessage::new(
                            n,
                            ParseMessageCode::WalkLinkHasOverlap,
                            format!("{} with overlap: {}", step_str(), link.overlap),
                        ));
                    }
                }
                Some(_) => {}
                None => {
                    errors.push(ParseMessage::new(
                        n,
                        ParseMessageCode::LinkNotFound,
                        step_str(),
                    ));

                    match options.handle_missing_bridge {
                        MissingBridgeOptions::HardSkip => {
                            errors.push(invalid_walk());
                            return (None, errors);
                        }
                        MissingBridgeOptions::CreateGhostLink => {
                            let prev_name = from_segment
                                .and_then(|idx| gfa.records[idx].as_segment())
                                .map_or(String::new(), |s| s.name.clone());

                            gfa.create_ghost_link(
                                prev_name,
                                prev_orientation,
                                segment_name.to_owned(),
                                orientation,
                                "*".to_string(),
                            );
                        }
                        MissingBridgeOptions::Ignore => {}
                    }
                }
            }
        }

        if has_range {
            gfa.walk_ranges
                .entry(walk_key)
                .or_default()
                .push((seq_start, seq_end, n));
        }

        (
            Some(Self {
                line_no: n,
                raw: raw.to_owned(),
                tags: std::mem::take(map),

                sample_id,
                hap_index,
                seq_id,
                seq_start: if seq_start_is_asterisk {
                    None
                } else {
                    Some(seq_start)
                },
                seq_end: if seq_end_is_asterisk {
                    None
                } else {
                    Some(seq_end)
                },
                walk: walk_steps,
            }),
            errors,
        )
    }

    pub fn to_raw_line(&self, _: GFAVersion, gfa: &GfaParser) -> String {
        self.to_raw_line_v1(gfa)
    }

    fn to_raw_line_v1(&self, gfa: &GfaParser) -> String {
        let sample_id = &self.sample_id;
        let hap_index = self.hap_index.to_string();
        let seq_id = &self.seq_id;

        let seq_start = match self.seq_start {
            Some(start) => start.to_string(),
            None => "*".to_string(),
        };

        let seq_end = match self.seq_end {
            Some(end) => end.to_string(),
            None => "*".to_string(),
        };

        let walk_str = self
            .walk
            .iter()
            .map(|step| {
                let step_id = step.segment_id as usize;
                format!(
                    "{}{}",
                    if step.orientation { '>' } else { '<' },
                    gfa.find_segment(step_id)
                        .as_ref()
                        .map_or_else(|| step_id.to_string(), |s| s.name.clone())
                )
            })
            .collect::<Vec<String>>()
            .join("");

        build_gfa_line(
            'W',
            &[
                sample_id, &hap_index, seq_id, &seq_start, &seq_end, &walk_str,
            ],
            &self.tags,
        )
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        errors::{ParseMessageCode, ParseMessageSeverity},
        gfa::{GfaParser, ParseOptions},
    };

    fn parse_lines(lines: &[&str]) -> GfaParser {
        let mut gfa = GfaParser::new();
        for line in lines {
            let _ = gfa.add_line(line, &ParseOptions::default());
        }
        gfa
    }

    fn count_code(gfa: &GfaParser, code: ParseMessageCode) -> usize {
        gfa.messages.iter().filter(|m| m.code == code).count()
    }

    #[test]
    fn reverse_complement_link_satisfies_walk_step() {
        // a+ -> b+ is the same link as b- -> a-
        let gfa = parse_lines(&[
            "S\ta\t*",
            "S\tb\t*",
            "L\ta\t+\tb\t+\t0M",
            "W\ts\t1\tc\t*\t*\t<b<a",
        ]);

        assert_eq!(count_code(&gfa, ParseMessageCode::LinkNotFound), 0);
        assert_eq!(gfa.walks().next().unwrap().walk.len(), 2);
        assert_eq!(gfa.links().count(), 1);
    }

    #[test]
    fn ghost_links_are_reused() {
        let gfa = parse_lines(&[
            "S\ta\t*",
            "S\tb\t*",
            "W\ts\t1\tc\t*\t*\t>a>b",
            "W\ts\t2\tc\t*\t*\t>a>b",
        ]);

        assert_eq!(count_code(&gfa, ParseMessageCode::LinkNotFound), 1);
        assert_eq!(gfa.links().count(), 1);
    }

    #[test]
    fn overlapping_walk_ranges() {
        let gfa = parse_lines(&[
            "S\ta\t*",
            "W\ts\t1\tc\t0\t10\t>a",
            "W\ts\t1\tc\t10\t20\t>a", // overlaps (inclusive)
            "W\ts\t1\tc\t21\t30\t>a",
            "W\ts\t2\tc\t0\t10\t>a", // different haplotype
            "W\ts\t1\tc\t*\t*\t>a",  // unknown range
        ]);

        assert_eq!(count_code(&gfa, ParseMessageCode::OverlappingWalkRange), 1);
        assert_eq!(gfa.walks().count(), 5);
    }

    #[test]
    fn test_working_walks() {
        let mut gfa = GfaParser::new();

        let _ = gfa.parse("test/walk.gfa", &ParseOptions::default());

        gfa.messages.iter().for_each(|e| {
            e.print_formatted_error();
        });

        let has_errors = gfa.messages.iter().any(|e| {
            e.severity() != ParseMessageSeverity::Warn && e.severity() != ParseMessageSeverity::Info
        });

        // TODO: write real test for walk
        assert!(!has_errors);
    }
}
