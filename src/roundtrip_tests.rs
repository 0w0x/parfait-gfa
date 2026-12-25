//! Opening a file and writing it back shouldn't change it, whatever its version.

use crate::errors::ParseMessageCode::{self, *};
use crate::gfa::{GFAVersion, GfaParser, MissingBridgeOptions, MissingSegmentOptions, ParseOptions};

/// Parses `text` through a temporary file, as only [`GfaParser::parse`] works on whole files.
fn parse(test: &str, text: &str) -> GfaParser {
    let path = std::env::temp_dir().join(format!("parfait-gfa-{}-{test}.gfa", std::process::id()));
    std::fs::write(&path, text).unwrap();

    let mut gfa = GfaParser::new();
    gfa.parse(
        &path,
        &ParseOptions {
            substitute_path_overlaps: false,
            handle_missing_segment: MissingSegmentOptions::Ignore,
            handle_missing_bridge: MissingBridgeOptions::Ignore,
            ..ParseOptions::default()
        },
    )
    .unwrap();

    std::fs::remove_file(path).unwrap();
    gfa
}

fn write(test: &str, gfa: &GfaParser) -> String {
    let path = std::env::temp_dir().join(format!("parfait-gfa-{}-{test}-out.gfa", std::process::id()));
    gfa.write_to_file(path.to_str().unwrap(), gfa.version.clone()).unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::remove_file(path).unwrap();
    text
}

fn assert_unchanged(test: &str, text: &str) -> GfaParser {
    let gfa = parse(test, text);
    assert_eq!(write(test, &gfa), text);
    gfa
}

fn codes(gfa: &GfaParser) -> Vec<&ParseMessageCode> {
    gfa.messages.iter().map(|m| &m.code).collect()
}

const V1: &str = "\
# made by hand
H\tVN:Z:1.0\tab:Z:x
S\ta\tACGT\tKC:i:5000000000\tdp:f:12.50\tLN:i:4
# about b
X\tcustom\tline
S\tb\t*\tLN:i:10
L\ta\t+\tb\t-\t2M\tzz:B:i,1,2\tMQ:i:3
C\tb\t+\ta\t-\t3\t4M
# paths
P\tp1\ta+,b-\t2M
P\tp2\ta+,b-\t*
# the end
";

#[test]
fn v1_0_is_unchanged() {
    assert_eq!(assert_unchanged("v1_0", V1).version, GFAVersion::V1);
}

#[test]
fn v1_1_is_unchanged() {
    let text = format!("{}W\ts\t1\tchr1\t0\t14\t>a<b\n", V1.replace("VN:Z:1.0", "VN:Z:1.1"));
    let text = text.replace("# the end\n", "");
    assert_eq!(assert_unchanged("v1_1", &text).version, GFAVersion::V1_1);
}

#[test]
fn v1_2_is_unchanged() {
    let text = "\
H\tVN:Z:1.2
S\ta\tACGT
S\tb\tACGT
S\tc\tACGT
L\ta\t+\tb\t+\t0M
J\tb\t+\tc\t+\t100
P\tp\ta+,b+;c+\t*
P\trev\tc-;b-,a-\t*
";
    assert_eq!(assert_unchanged("v1_2", text).version, GFAVersion::V1_2);
}

const V2: &str = "\
# graph
H\tVN:Z:2.0\tTS:i:100
H\tab:Z:second header
S\ta\t4\tACGT
S\t=y\t12\t*
S\tx+\t4\tACGT
E\te1\ta+\t=y-\t1\t4$\t9\t12$\t3M
E\t*\ta+\tx++\t0\t4$\t0\t4$\t2,4\tTS:i:50
G\tg1\ta+\tx+-\t-20\t*
F\ta\tread1-\t0\t4$\t10\t14\t*
O\touter\tinner+ e1-
O\tinner\ta+ =y-\taa:Z:later
U\t*\tx+ outer e1
";

#[test]
fn v2_is_unchanged() {
    let gfa = assert_unchanged("v2", V2);
    assert_eq!(gfa.version, GFAVersion::V2);
    assert_eq!(gfa.trace, Some(100));

    // one namespace, forward references, and IDs that v1 doesn't allow are all fine
    let ok = [DuplicateHeader, HeaderNotOnFirstLine, IsolatedSegment, DeadEndTip, SelfBridge];
    assert!(codes(&gfa).iter().all(|c| ok.contains(c)), "{:?}", gfa.messages);
}

#[test]
fn version_is_worked_out_without_a_tag() {
    let cases = [
        ("S\ta\t4\tACGT\n", GFAVersion::V2),
        ("H\tTS:i:5\nS\ta\t4\t*\n", GFAVersion::V2),
        ("S\ta\tACGT\tLN:i:4\n", GFAVersion::V1),
        ("S\ta\tACGT\nW\ts\t1\tc\t0\t4\t>a\n", GFAVersion::V1_1),
        ("S\ta\tACGT\nS\tb\t*\nJ\ta\t+\tb\t+\t*\n", GFAVersion::V1_2),
        ("H\tVN:Z:2\nS\ta\t4\tACGT\n", GFAVersion::V2),
        ("H\tVN:Z:1\nS\ta\tACGT\n", GFAVersion::V1),
        ("H\tab:Z:x\nH\tVN:Z:2.0\nS\ta\t4\tACGT\n", GFAVersion::V2),
    ];

    for (i, (text, version)) in cases.into_iter().enumerate() {
        let gfa = parse(&format!("version{i}"), text);
        assert_eq!(gfa.version, version, "{text}");
        assert_eq!(gfa.segments().next().unwrap().get_length(), 4, "{text}");
    }
}

#[test]
fn lines_that_cannot_be_parsed_are_kept() {
    let text = "\
H\tVN:Z:2.0
S\ta\t4\tACGT
E\tbad\ta\ta+\t0\t4$\t0\t4$\t*
";
    let gfa = assert_unchanged("unparsed", text);
    assert_eq!(gfa.edges().count(), 0);
}

#[test]
fn v2_records_in_a_v1_file_are_not_converted() {
    assert_unchanged(
        "mixed",
        "H\tVN:Z:1.0\nS\ta\tACGT\nS\tb\tACGT\nG\tg\ta+\tb+\t5\t*\nU\tu\ta b\n",
    );
}

#[test]
fn groups_are_checked() {
    let base = "H\tVN:Z:2.0\nS\ta\t4\tACGT\n";
    let cases = [
        ("O\to\tmissing+\n", GroupMemberNotFound),
        ("O\to\ta\n", InvalidPathStepOrientation),
        ("U\tu\ta\nO\to\tu+\n", InvalidGroupMember),
        ("O\to\tp+\nO\tp\to-\n", GroupCycle),
        ("U\tu\ta u\n", GroupCycle),
    ];

    for (i, (text, code)) in cases.into_iter().enumerate() {
        let gfa = parse(&format!("groups{i}"), &format!("{base}{text}"));
        assert_eq!(codes(&gfa).iter().filter(|c| ***c == code).count(), 1, "{text}");
    }
}

#[test]
fn paths_can_share_names_with_other_records() {
    let gfa = parse(
        "names",
        "H\tVN:Z:1.0\nS\ta\tAC\nS\ta_1\tAC\nS\ta\tAC\nP\ta\ta+\t*\nP\ta\ta+\t*\n",
    );

    // segments still have to be unique, even from names that were already like that
    let segments: Vec<_> = gfa.segments().map(|s| s.name.as_str()).collect();
    assert_eq!(segments, ["a", "a_1", "a_2"]);

    let paths: Vec<_> = gfa.paths().map(|p| p.name.as_str()).collect();
    assert_eq!(paths, ["a", "a_1"]);
}

#[test]
fn length_is_known_without_a_stored_sequence() {
    let path = std::env::temp_dir().join(format!("parfait-gfa-{}-length.gfa", std::process::id()));
    std::fs::write(&path, "S\ta\tACGT\nS\tb\t*\tLN:i:9\nS\tc\tACGT\nbad\nP\tbad\n").unwrap();

    let mut gfa = GfaParser::new();
    let options = ParseOptions { store_sequences: false, ..ParseOptions::default() };
    gfa.parse(&path, &options).unwrap();
    std::fs::remove_file(path).unwrap();

    let segments: Vec<_> = gfa.segments().map(|s| (s.get_length(), s.tags.contains("LN"))).collect();
    assert_eq!(segments, [(4, false), (9, true), (4, false)]);
    assert_eq!(gfa.unreadable_lines, ["P\tbad"]);
}

/// The options that parfait opens files with, which make ghosts for anything that's missing.
fn parse_with_ghosts(test: &str, text: &str) -> GfaParser {
    let path = std::env::temp_dir().join(format!("parfait-gfa-{}-{test}.gfa", std::process::id()));
    std::fs::write(&path, text).unwrap();
    let mut gfa = GfaParser::new();
    let options = ParseOptions { substitute_path_overlaps: false, ..ParseOptions::default() };
    gfa.parse(&path, &options).unwrap();
    std::fs::remove_file(path).unwrap();
    gfa
}

#[test]
fn ghosts_are_not_written() {
    let text = "\
H\tVN:Z:1.2
S\ta\tACGT
S\tb\tACGT
L\ta\t+\tgone\t+\t0M
L\tself\t+\tself\t-\t0M
J\tself2\t+\tself2\t+\t10
P\tp\ta+,x-,y+,b+,a+\t*
W\ts\t1\tc\t0\t4\t>a>x>y<gone>b
";
    let gfa = parse_with_ghosts("ghosts", text);

    // a+ -> b+ is the only pair of steps where there's something to join: the rest go through ghosts
    let ghost_links: Vec<_> = gfa.links().filter(|l| l.tags.has_flag("ghost")).collect();
    assert_eq!(ghost_links.len(), 1);
    assert_eq!((ghost_links[0].from_segment.as_str(), ghost_links[0].to_segment.as_str()), ("b", "a"));

    // both ends of a link to itself are the same ghost
    let ghosts: Vec<_> = gfa.segments().filter(|s| s.tags.has_flag("ghost")).map(|s| s.name.as_str()).collect();
    assert_eq!(ghosts, ["gone", "self", "self2", "x", "y"]);

    assert_eq!(write("ghosts", &gfa), text);
}

#[test]
fn names_with_separators_are_unchanged() {
    let text = "\
H\tVN:Z:1.2
S\ta,b\tACGT
S\tc;d\tACGT
S\te+\tACGT
P\tp\ta,b+,c;d-,e++\t*
";
    let gfa = assert_unchanged("separators", text);
    assert_eq!(gfa.paths().next().unwrap().steps.len(), 3);

    // steps without an orientation are still read one by one
    let gfa = parse("no-orientation", "S\ts1\tACGT\nS\ts2\tACGT\nP\tp\ts1,s2,s1+\t*\n");
    assert_eq!(gfa.paths().next().unwrap().steps.len(), 3);
}

#[test]
fn records_that_would_change_are_refused() {
    use crate::line::{path::{Path, Step}, record::GfaRecord, segment::Segment, walk::Walk};

    let options = ParseOptions { handle_missing_segment: MissingSegmentOptions::Ignore, handle_missing_bridge: MissingBridgeOptions::Ignore, ..ParseOptions::default() };
    let graph = |name: &str| {
        let mut gfa = GfaParser::new();
        gfa.add_line("H\tVN:Z:1.1", &options).unwrap();
        gfa.add_line(&format!("S\t{name}\tACGT"), &options).unwrap();
        gfa
    };
    let step = || vec![Step { segment_id: 2, orientation: true }];
    let segment = |name: &str| GfaRecord::Segment(Segment { name: name.into(), sequence: "AC".into(), ..Segment::default() });
    let path = |name: &str| GfaRecord::Path(Path { name: name.into(), steps: step(), ..Path::default() });
    let walk = |sample: &str| GfaRecord::Walk(Walk { sample_id: sample.into(), seq_id: "c".into(), walk: step(), ..Walk::default() });

    assert!(graph("a").add_record_exact(segment("b"), &options).is_ok());
    assert!(graph("a").add_record_exact(path("a"), &options).is_ok());
    assert!(graph("a").add_record_exact(walk("s"), &options).is_ok());

    let refused = |name: &str, record: GfaRecord| graph(name).add_record_exact(record, &options).unwrap_err()[0].code.clone();
    assert_eq!(refused("a", segment("a")), NamespaceCollision);
    assert_eq!(refused("a", segment("my name")), InvalidID);
    assert_eq!(refused("a", path("my path")), InvalidID);
    refused("a", segment("b\tc"));
    refused("a", segment("b\nc"));
    refused("a", walk("s\tt"));
    // walks can't have names with > or < in them
    refused("a>b", walk("s"));
}
