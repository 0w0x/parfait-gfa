use crate::errors::ParseMessage;
use crate::errors::ParseMessageCode;
use crate::gfa::GfaParser;
use crate::gfa::MissingSegmentOptions;
use crate::gfa::ParseOptions;
use crate::line::utils::is_valid_v2_id;

/// Reads the ID of a group; `*` means that it doesn't have one.
pub fn parse_group_name(
    gfa: &mut GfaParser,
    name: &str,
    n: usize,
    errors: &mut Vec<ParseMessage>,
) -> Option<String> {
    if name == "*" {
        return None;
    }

    if !is_valid_v2_id(name) {
        errors.push(ParseMessage::new(n, ParseMessageCode::InvalidID, name.to_owned()));
        return None;
    }

    Some(gfa.ensure_name_unique(n, name.to_owned()))
}

/// Checks that a member exists, reporting it and following `handle_missing_segment` if it doesn't.
/// Returns false if the whole group should be skipped.
pub fn check_group_member(
    gfa: &mut GfaParser,
    member: &str,
    n: usize,
    options: &ParseOptions,
    errors: &mut Vec<ParseMessage>,
) -> bool {
    // groups can refer to groups further down the file
    if gfa.is_name_in_namespace(member) || gfa.declared_groups.contains(member) {
        return true;
    }

    errors.push(ParseMessage::new(
        n,
        ParseMessageCode::GroupMemberNotFound,
        member.to_owned(),
    ));

    match options.handle_missing_segment {
        MissingSegmentOptions::CreateGhost => {
            gfa.create_ghost_segment(member.to_owned());
            true
        }
        MissingSegmentOptions::HardSkip => {
            errors.push(ParseMessage::new(
                n,
                ParseMessageCode::InvalidGroup,
                member.to_owned(),
            ));
            false
        }
        MissingSegmentOptions::SoftSkip | MissingSegmentOptions::Ignore => true,
    }
}
