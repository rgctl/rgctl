/// Each class occupies one line. The expected lines identify exactly which
/// methods need fresh analysis, including the two methods named `score`.
pub fn revisions() -> impl Iterator<Item = (&'static str, String, &'static [u32])> {
    [
        ("cold", "First", 0, &[1, 2, 3][..]),
        ("warm", "First", 0, &[]),
        ("body edit", "First", 1, &[3]),
        ("same-width rename", "Other", 1, &[1]),
        ("longer rename", "Renamed", 1, &[1, 2, 3]),
    ]
    .into_iter()
    .map(|(case, owner, value, rebuilt)| {
        let source = format!(
            "class {owner} {{ int score(int v) {{ return v; }} }}\n\
             class Second {{ int score(int v) {{ return v; }} }}\n\
             class Trigger {{ int touch() {{ return {value}; }} }}\n"
        );
        (case, source, rebuilt)
    })
}
