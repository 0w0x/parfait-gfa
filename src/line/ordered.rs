use crate::errors::ParseMessage;
use crate::errors::ParseMessageCode;
use crate::gfa::GFAVersion;
use crate::gfa::GfaParser;
use crate::gfa::ParseOptions;
use crate::line::group::check_group_member;
use crate::line::group::parse_group_name;
use crate::line::utils::DirectedReference;
use crate::line::utils::build_gfa_line;
use crate::optional_field::TagMap;

#[derive(Debug, Clone, Default)]
pub struct OrderedGroup {
    pub line_no: usize,
    pub raw: String,
    pub tags: TagMap,

    /// None if the group is anonymous (`*`)
    pub name: Option<String>,
    pub members: Vec<DirectedReference>,
}

pub static REQ_COLUMNS_ORDERED: usize = 3;

impl OrderedGroup {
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
        let name = parse_group_name(gfa, parts[1], n, &mut errors);

        let mut members = vec![];
        for member in parts[2].split_ascii_whitespace() {
            let (name, direction) = match member.strip_suffix(['+', '-']) {
                Some(name) => (name, member.ends_with('+')),
                None => {
                    errors.push(ParseMessage::new(
                        n,
                        ParseMessageCode::InvalidPathStepOrientation,
                        member.to_owned(),
                    ));
                    (member, true)
                }
            };

            if !check_group_member(gfa, name, n, options, &mut errors) {
                return (None, errors);
            }

            members.push(DirectedReference {
                reference: name.to_owned(),
                direction,
            });
        }

        (
            Some(Self {
                line_no: n,
                raw: raw.to_owned(),
                tags: std::mem::take(map),

                name,
                members,
            }),
            errors,
        )
    }

    pub fn to_raw_line(&self, version: GFAVersion) -> String {
        match version {
            GFAVersion::V2 => self.to_raw_line_v2(),
            _ => self.to_raw_line_v1(),
        }
    }

    fn to_raw_line_v1(&self) -> String {
        // TODO: convert ordered groups to v1 paths
        "".to_string()
    }

    fn to_raw_line_v2(&self) -> String {
        let name = self.name.as_deref().unwrap_or("*");
        let members: Vec<String> = self.members.iter().map(|m| m.to_string()).collect();
        build_gfa_line('O', &[name, &members.join(" ")], &self.tags)
    }
}
