use crate::gfa::GFAVersion;
use crate::gfa::ParseOptions;
use crate::line::record::GfaRecord;
use crate::line::utils::build_gfa_line;
use crate::optional_field::FieldType;
use crate::optional_field::OptionalField;
use crate::optional_field::OptionalFieldValue;
use crate::errors::ParseMessageCode;
use crate::errors::ParseMessage;
use crate::gfa::GfaParser;
use crate::optional_field::TagMap;

#[derive(Debug, Clone, Default)]
pub struct Header {
    pub line_no: usize,
    pub raw: String,
    pub tags: TagMap,

    pub version: Option<String>,
}

pub static REQ_COLUMNS_HEADER: usize = 1; // technically the version tag is not a required column

impl Header {
    pub fn new() -> Self {
        Self {
            line_no: 0,
            raw: String::new(),
            tags: TagMap::from_vec(vec![OptionalField {
                tag: "VN".to_string(),
                type_: FieldType::String,
                value: OptionalFieldValue::String("1.0".to_string()),
            }]),
            version: "1.0".to_string().into(),
        }
    }

    pub fn parse_line(
        (gfa, _, raw, n, map , _): (&mut GfaParser, &[&str], &str, usize, &mut TagMap, &ParseOptions),
    ) -> (Option<Self>, Vec<ParseMessage>) {
        let mut errors = vec![];

        let is_duplicate_header = gfa
            .records
            .iter()
            .any(|r| matches!(r, GfaRecord::Header(_)));

        if is_duplicate_header {
            errors.push(ParseMessage::new(
                n,
                ParseMessageCode::DuplicateHeader,
                raw.to_owned(),
            ));
        }

        let declared = map.get::<String>("VN");

        match declared.clone().map(GFAVersion::from) {
            Some(GFAVersion::Unknown) => errors.push(ParseMessage::new(
                n,
                ParseMessageCode::UnknownVersion,
                declared.unwrap_or_default(),
            )),
            Some(version) if !is_duplicate_header => gfa.version = version,
            _ => {}
        }

        if is_duplicate_header {
            // the version always goes on the first header
            map.remove_tag("VN");
        } else {
            // GfaParser::parse has already worked out the version of a file that doesn't declare
            // one, so this is only for lines that are added by hand
            if gfa.version == GFAVersion::Unknown {
                gfa.version = GFAVersion::V1;
            }

            map.add_tag("VN", OptionalFieldValue::String(gfa.version.to_string()));
        }

        if let Some(spacing) = map.get::<i32>("TS") {
            gfa.trace = Some(spacing);
        }

        (
            Some(Self {
                line_no: n,
                raw: raw.to_owned(),
                tags: map.clone(),
                version: Some(gfa.version.to_string()),
            }),
            errors,
        )
    }

    pub fn to_raw_line(&self, version: GFAVersion) -> String {
        let mut tags = self.tags.clone();

        // only the first header has a version
        if tags.contains("VN") {
            tags.add_tag("VN", OptionalFieldValue::String(version.to_string()));
        }

        build_gfa_line('H', &[], &tags)
    }
}
