use crate::gfa::GFAVersion;
use crate::line::bridge::BridgeType;
use crate::line::record::GfaRecord;
use crate::gfa::MissingBridgeOptions;
use crate::gfa::MissingSegmentOptions;
use crate::gfa::ParseOptions;
use crate::line::utils::build_gfa_line;
use crate::line::utils::is_valid_cigar;

use crate::errors::ParseMessageCode;

use crate::errors::ParseMessage;

use crate::gfa::GfaParser;
use crate::line::utils::is_valid_name;
use crate::optional_field::TagMap;

#[derive(Debug, Clone, Default)]
pub struct Path {
    pub line_no: usize,
    pub raw: String,
    pub tags: TagMap,

    pub name: String,
    pub steps: Vec<Step>,
    pub overlaps: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct Step {
    pub segment_id: u32,
    pub orientation: bool, // true for +, false for -
}

pub static REQ_COLUMNS_PATH: usize = 4;

impl Path {
    pub fn parse_line(
        (gfa, parts, raw, n, map, options): (
            &mut GfaParser,
            &[&str],
            &str,
            usize,
            &mut TagMap,
            &ParseOptions,
        )
    ) -> (Option<Self>, Vec<ParseMessage>) {
        let mut errors = vec![];

        if !is_valid_name(parts[1]) {
            errors.push(ParseMessage::new(
                n,
                ParseMessageCode::InvalidID,
                parts[1].to_owned(),
            ));
            
            return (None, errors);
        }

        let name = gfa.ensure_path_name_unique(n, parts[1].to_string());

        let steps_str = split_steps(parts[2], gfa);
        let mut overlaps_str = parts[3].split(",").collect::<Vec<&str>>();

        let mut steps: Vec<Step> = Vec::with_capacity(steps_str.len());
        let mut overlaps: Vec<String> = Vec::with_capacity(steps_str.len());
        // (index into gfa.records, orientation) of the segment used by each step in steps_str,
        // or None if the step was skipped or its segment is missing
        let mut step_segments: Vec<Option<(usize, bool)>> = vec![None; steps_str.len()];

        let use_overlaps = if parts[3] == "*" {    
            // no overlaps provided
            false
        } else if steps_str.len() != (overlaps_str.len() + 1) {
            // overlaps must be one less than segments
            // don't use overlaps if there is a mismatch
            errors.push(ParseMessage::new(
                n,
                ParseMessageCode::PathOverlapLengthMismatch,
                raw.to_owned(),
            ));
            false
        } else {
            true
        };

        let mut prev_step: Option<(usize, bool)> = None;

        // parse each step in the path
        for (step_idx, path_step) in steps_str.iter().enumerate() {
            // shortest path step is 2 characters (A+)
            if path_step.len() < 2 {
                errors.push(ParseMessage::new(
                    n,
                    ParseMessageCode::InvalidPathStep,
                    path_step.to_string(),
                ));
                continue;
            }

            let (segment, orientation) = if let Some(s) = path_step.strip_suffix('+') {
                (s, true)
            } else if let Some(s) = path_step.strip_suffix('-') {
                (s, false)
            } else {
                errors.push(ParseMessage::new(
                    n,
                    ParseMessageCode::InvalidPathStepOrientation,
                    path_step.to_string(),
                ));
                (*path_step, true)
            };

            // we store the real overlap and set it to @
            // if everything checks out, we will replace it later
            let real_overlap = if use_overlaps {
                overlaps_str.get(step_idx).unwrap_or(&"@")
            } else {
                "@"
            };

            if use_overlaps && step_idx < overlaps_str.len() {
                overlaps_str[step_idx] = "@";
            }

            if segment.is_empty() {
                continue;
            }

            let graph_segment = match gfa.segment_idx_with_name(segment) {
                Some(idx) => Some(idx),
                None => {
                    errors.push(ParseMessage::new(
                        n,
                        ParseMessageCode::SegmentNotFound,
                        segment.to_owned(),
                    ));

                    match options.handle_missing_segment {
                        MissingSegmentOptions::HardSkip => {
                            errors.push(ParseMessage::new(
                                n,
                                ParseMessageCode::InvalidPath,
                                segment.to_owned(),
                            ));
                            return (None, errors);
                        }
                        MissingSegmentOptions::CreateGhost => {
                            gfa.create_ghost_segment(segment.to_owned());
                            Some(gfa.records.len() - 1)
                        }
                        MissingSegmentOptions::SoftSkip => continue,
                        MissingSegmentOptions::Ignore => None,
                    }
                }
            };

            let curr_step = graph_segment.map(|idx| (idx, orientation));

            // check that a link (or jump) connects this step to the previous one. a step to a segment
            // that isn't in the file can't have one, which has already been reported
            let linkable = |idx: usize| {
                options.handle_missing_bridge == MissingBridgeOptions::HardSkip || !gfa.is_ghost(idx)
            };
            let both = prev_step.zip(graph_segment).filter(|&((prev_idx, _), idx)| linkable(prev_idx) && linkable(idx));

            if let Some(((prev_idx, prev_orientation), curr_idx)) = both {
                let kinds = [BridgeType::Link, BridgeType::Jump];

                let found_link = gfa
                    .find_step_bridge(prev_idx, prev_orientation, curr_idx, orientation, &kinds)
                    .is_some()
                    // an "implicit" link is A+ -> B+ when the path step is A- -> B-
                    // (exact direction only: with reverse complements any link between A and B would count)
                    || (options.allow_implicit_links && {
                        let prev = gfa.records[prev_idx].as_segment().expect("prev_step holds a segment");
                        let curr = gfa.records[curr_idx].as_segment().expect("graph_segment holds a segment");
                        gfa.find_bridge(prev, !orientation, &curr.name, !prev_orientation, &kinds).is_some()
                    });

                if !found_link {
                    let segment_name = |idx: usize| {
                        gfa.records[idx].as_segment().map_or(String::new(), |s| s.name.clone())
                    };
                    let (prev_name, curr_name) = (segment_name(prev_idx), segment_name(curr_idx));

                    errors.push(ParseMessage::new(
                        n,
                        ParseMessageCode::LinkNotFound,
                        format!(
                            "path step: {}{} -> {}{}",
                            prev_name,
                            if prev_orientation { "+" } else { "-" },
                            curr_name,
                            if orientation { "+" } else { "-" }
                        ),
                    ));

                    match options.handle_missing_bridge {
                        MissingBridgeOptions::HardSkip => {
                            errors.push(ParseMessage::new(
                                n,
                                ParseMessageCode::InvalidPath,
                                name,
                            ));
                            return (None, errors);
                        }
                        MissingBridgeOptions::CreateGhostLink => {
                            gfa.create_ghost_link(
                                prev_name,
                                prev_orientation,
                                curr_name,
                                orientation,
                                "*".to_string(),
                            );
                        }
                        MissingBridgeOptions::Ignore => {}
                    }
                }
            }

            prev_step = curr_step;
            step_segments[step_idx] = curr_step;

            // if we have a valid overlap, we store it
            // the @ marks it to be skipped when we process the overlaps
            if use_overlaps && step_idx < overlaps_str.len() {
                overlaps_str[step_idx] = real_overlap;
            }

            steps.push(Step {
                segment_id: graph_segment.map_or(0, |idx| gfa.records[idx].line_no() as u32),
                orientation,
            });
        }

        if use_overlaps {
            for (step_index, overlap) in overlaps_str.iter().enumerate() {
                // if we've decided to skip a step for some reason, skip the overlap as well
                if *overlap == "@" {
                    // set the last step's overlap to *, since it doesn't apply anymore
                    // now that the step was skipped
                    overlaps.pop();
                    overlaps.push("*".to_string());
                    continue;
                }

                if !is_valid_cigar(overlap) && *overlap != "*" {
                    errors.push(ParseMessage::new(
                        n,
                        ParseMessageCode::InvalidCIGAR,
                        overlap.to_string(),
                    ));
                    overlaps.push("*".to_string());
                    continue;
                }

                // if overlap is *, we substitute it with the link overlap if possible
                if *overlap == "*" && options.substitute_path_overlaps {
                    let link_overlap = match (step_segments[step_index], step_segments.get(step_index + 1)) {
                        (Some((from, from_orientation)), Some(&Some((to, to_orientation)))) => {
                            let to_name = &gfa.records[to].as_segment().expect("step_segments holds segments").name;
                            let from = gfa.records[from].as_segment().expect("step_segments holds segments");

                            // reverse complement links are not used here: their CIGAR would need reversing
                            gfa.find_bridge(from, from_orientation, to_name, to_orientation, &[BridgeType::Link])
                                .and_then(GfaRecord::as_link)
                                .map(|link| link.overlap.clone())
                        }
                        _ => None,
                    };

                    overlaps.push(link_overlap.unwrap_or_else(|| "*".to_string()));
                    continue;
                }

                // if cigar is valid, add it to the overlaps
                overlaps.push(overlap.to_string());
            }
        }

        (
            Some(Self {
                line_no: n,
                raw: raw.to_owned(),
                tags: std::mem::take(map),

                name,
                steps,
                overlaps,
            }),
            errors,
        )
    }

    pub fn to_raw_line(&self, _: GFAVersion, gfa: &GfaParser) -> String {
        self.to_raw_line_v1(gfa)
    }

    fn to_raw_line_v1(&self, gfa: &GfaParser) -> String {
        let name = self.name.as_str();
        let mut steps = String::new();

        for (i, step) in self.steps.iter().enumerate() {
            if i > 0 {
                steps.push(if is_jump(gfa, &self.steps[i - 1], step) { ';' } else { ',' });
            }
            if let Some(segment) = gfa.find_segment(step.segment_id as usize) {
                steps.push_str(&segment.name);
            }
            steps.push(if step.orientation { '+' } else { '-' });
        }

        let overlaps = if self.overlaps.is_empty() {
            "*".to_string()
        } else {
            self.overlaps.join(",")
        };

        build_gfa_line('P', &[name, &steps, &overlaps], &self.tags)
    }
}

/// Splits a path into its steps. Names can have commas and semicolons in them, so only the ones after
/// an orientation separate steps.
fn split_steps<'a>(steps: &'a str, gfa: &GfaParser) -> Vec<&'a str> {
    let is_separator = |b: u8| b == b',' || b == b';';
    let bytes = steps.as_bytes();

    let mut result = Vec::new();
    let mut start = 0;
    let mut has_inner_separator = false;

    for end in 0..=bytes.len() {
        if end < bytes.len() {
            if !is_separator(bytes[end]) {
                continue;
            }
            if end == start || !matches!(bytes[end - 1], b'+' | b'-') {
                has_inner_separator = true;
                continue;
            }
        }

        let step = &steps[start..end];
        // it could also be a few steps that are missing their orientation
        let name = step.strip_suffix(['+', '-']).unwrap_or(step);
        if has_inner_separator && gfa.segment_idx_with_name(name).is_none() {
            result.extend(step.split([',', ';']));
        } else {
            result.push(step);
        }

        start = end + 1;
        has_inner_separator = false;
    }

    result
}

/// Whether two steps are only connected by a jump, which v1.2 paths write as `a+;b+`.
fn is_jump(gfa: &GfaParser, from: &Step, to: &Step) -> bool {
    let (Some(from_idx), Some(to_idx)) = (
        gfa.record_idx(from.segment_id as usize),
        gfa.record_idx(to.segment_id as usize),
    ) else {
        return false;
    };

    // most segments don't have any jumps
    if !gfa.records[from_idx].as_segment().is_some_and(|s| {
        !s.outgoing_jumps.is_empty() || !s.incoming_jumps.is_empty()
    }) {
        return false;
    }

    let connected_by = |kind| {
        gfa.find_step_bridge(from_idx, from.orientation, to_idx, to.orientation, &[kind])
            .is_some()
    };
    connected_by(BridgeType::Jump) && !connected_by(BridgeType::Link)
}



#[cfg(test)]
mod tests {
    use crate::{errors::{ParseMessageCode, ParseMessageSeverity}, gfa::{GfaParser, MissingBridgeOptions, ParseOptions}};

    fn parse_lines(lines: &[&str], options: &ParseOptions) -> GfaParser {
        let mut gfa = GfaParser::new();
        for line in lines {
            let _ = gfa.add_line(line, options);
        }
        gfa
    }

    fn link_not_found(gfa: &GfaParser) -> usize {
        gfa.messages.iter().filter(|m| m.code == ParseMessageCode::LinkNotFound).count()
    }

    const GRAPH: [&str; 3] = ["S\ta\t*", "S\tb\t*", "L\ta\t+\tb\t+\t0M"];

    fn with_graph(path: &'static str) -> Vec<&'static str> {
        GRAPH.iter().copied().chain([path]).collect()
    }

    #[test]
    fn linked_steps_are_valid() {
        // direct and reverse complement (a+ -> b+ == b- -> a-)
        for path in ["P\tp\ta+,b+\t*", "P\tp\tb-,a-\t*"] {
            let gfa = parse_lines(&with_graph(path), &ParseOptions::default());
            assert_eq!(link_not_found(&gfa), 0, "{path}");
            assert_eq!(gfa.links().count(), 1, "{path}");
        }
    }

    #[test]
    fn missing_link_is_reported() {
        let gfa = parse_lines(&with_graph("P\tp\tb+,a+\t*"), &ParseOptions::default());

        assert_eq!(link_not_found(&gfa), 1);
        assert_eq!(gfa.links().count(), 2, "a ghost link should be created");
        assert_eq!(gfa.paths().next().unwrap().steps.len(), 2);
    }

    #[test]
    fn missing_link_hard_skip() {
        let options = ParseOptions {
            handle_missing_bridge: MissingBridgeOptions::HardSkip,
            ..ParseOptions::default()
        };
        let mut gfa = parse_lines(&GRAPH, &options);
        let errors = gfa.add_line("P\tp\tb+,a+\t*", &options).expect_err("path should be skipped");

        assert!(errors.iter().any(|e| e.code == ParseMessageCode::LinkNotFound));
        assert_eq!(gfa.paths().count(), 0);
    }

    #[test]
    fn implicit_links() {
        // a- -> b- is only satisfied by the a+ -> b+ link when implicit links are allowed
        let gfa = parse_lines(&with_graph("P\tp\ta-,b-\t*"), &ParseOptions::default());
        assert_eq!(link_not_found(&gfa), 0);

        let options = ParseOptions {
            allow_implicit_links: false,
            ..ParseOptions::default()
        };
        let gfa = parse_lines(&with_graph("P\tp\ta-,b-\t*"), &options);
        assert_eq!(link_not_found(&gfa), 1);
    }

    #[test]
    fn test_working_path() {
        let mut gfa = GfaParser::new();

        let _ = gfa.parse("test/path.gfa", &ParseOptions::default());
    
        gfa.messages.iter().for_each(|e| {
            e.print_formatted_error();
        });

        let has_errors = gfa.messages.iter().any(|e| e.severity() != ParseMessageSeverity::Warn && e.severity() != ParseMessageSeverity::Info);
        
        // TODO: write real test for path
        assert!(!has_errors);
    }
}