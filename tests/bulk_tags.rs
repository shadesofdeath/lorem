//! Bulk tag editing engine (Faz 28 preparation, `tags::bulk`): every operation with
//! English and Turkish samples, regular-expression and pattern errors, order
//! dependence, multi-value behaviour, validation, edit generation, an undo round trip
//! on real files and an ignored benchmark.

use lorem::audio::fixtures::{self, sweep, Pcm};
use lorem::playlist::titleformat::{Problem, ProblemKind};
use lorem::tags::bulk::{
    change_case, check, preview, tidy, CaseMode, ChangeError, Feat, FieldValues, Item, Note,
    NoteKind, Op, OpError, OpErrorKind, Preview, Restart, Target, TextLang, Value,
};
use lorem::tags::fields;
use lorem::tags::filename::PatternError;
use lorem::tags::write::{self, Edit};
use lorem::util::regex::RegexErrorKind;
use std::path::{Path, PathBuf};

fn s(v: &[&str]) -> Vec<String> {
    v.iter().map(|x| x.to_string()).collect()
}

fn item(path: &str, fields: &[(&str, &[&str])]) -> Item {
    Item::new(
        path,
        fields.iter().map(|(n, v)| (n.to_string(), s(v))).collect(),
    )
}

fn names(v: &[&str]) -> Target {
    Target::Fields(s(v))
}

fn set_text(field: &str, text: &str) -> Op {
    Op::Set {
        field: field.into(),
        value: Value::Text(text.into()),
        only_if_empty: false,
    }
}

fn set_template(field: &str, template: &str) -> Op {
    Op::Set {
        field: field.into(),
        value: Value::Template(template.into()),
        only_if_empty: false,
    }
}

fn replace(
    target: Target,
    find: &str,
    with: &str,
    regex: bool,
    ignore_case: bool,
    all: bool,
) -> Op {
    Op::Replace {
        target,
        find: find.into(),
        with: with.into(),
        regex,
        ignore_case,
        all,
    }
}

fn case(target: Target, mode: CaseMode, lang: TextLang) -> Op {
    Op::Case { target, mode, lang }
}

/// New values of `name` for item `i`; `None` when the field does not change.
fn new_field(p: &Preview, i: usize, name: &str) -> Option<Vec<String>> {
    p.items[i]
        .changes
        .iter()
        .find(|c| c.name == name)
        .map(|c| c.new.clone())
}

/// (name, new values) of every change of item `i`, in preview order.
fn changes(p: &Preview, i: usize) -> Vec<(String, Vec<String>)> {
    p.items[i]
        .changes
        .iter()
        .map(|c| (c.name.clone(), c.new.clone()))
        .collect()
}

fn pairs(v: &[(&str, &[&str])]) -> Vec<(String, Vec<String>)> {
    v.iter().map(|(n, x)| (n.to_string(), s(x))).collect()
}

fn op_errors(p: &Preview) -> Vec<(usize, OpErrorKind)> {
    p.op_errors.iter().map(|e| (e.op, e.kind.clone())).collect()
}

// ---- set ----

#[test]
fn set_text_and_templates() {
    let items = vec![
        item(
            r"C:\Müzik\Barış Manço\Dağlar Dağlar\01 - Dağlar Dağlar.flac",
            &[
                ("Artist", &["Barış Manço"]),
                ("Album", &["Dağlar Dağlar"]),
                ("Title", &["Dağlar Dağlar"]),
            ],
        )
        .with_extra("codec", "FLAC"),
        item(
            r"D:\Music\Northern Static\Low Tide Radio\03 Paper Boats.mp3",
            &[
                ("Artist", &["Northern Static", "Mara Velden"]),
                ("Album", &["Low Tide Radio"]),
                ("Title", &["Paper Boats"]),
                ("Album artist", &["Northern Static"]),
            ],
        ),
    ];
    let ops = vec![
        set_template("Comment", "{artist} – {album}"),
        Op::Set {
            field: "album artist".into(),
            value: Value::Template("{artist}".into()),
            only_if_empty: true,
        },
        set_text("GENRE", "Rock; Pop"),
        set_template("mood", "{foldername} / {filestem}"),
        set_template("Date", "[{date}]"),
        set_template("DESCRIPTION", "{title}[ ({codec})] · {filename}"),
    ];
    let p = preview(&items, &ops);
    assert!(p.op_errors.is_empty(), "{:?}", p.op_errors);
    let description = fields::canonical_name("DESCRIPTION").expect("valid name");
    assert_eq!(
        changes(&p, 0),
        vec![
            ("Genre".to_string(), s(&["Rock", "Pop"])),
            ("Album artist".to_string(), s(&["Barış Manço"])),
            ("Comment".to_string(), s(&["Barış Manço – Dağlar Dağlar"])),
            (
                description.clone(),
                s(&["Dağlar Dağlar (FLAC) · 01 - Dağlar Dağlar.flac"])
            ),
            (
                "MOOD".to_string(),
                s(&["Dağlar Dağlar / 01 - Dağlar Dağlar"])
            ),
        ]
    );
    // Multi-value fields are joined with "; " in templates; a field that has a value
    // keeps it with `only_if_empty`; an empty template result changes nothing here.
    assert_eq!(
        new_field(&p, 1, "Comment"),
        Some(s(&["Northern Static; Mara Velden – Low Tide Radio"]))
    );
    assert_eq!(new_field(&p, 1, "Album artist"), None);
    assert_eq!(new_field(&p, 1, "Date"), None);
    assert_eq!(
        new_field(&p, 1, &description),
        Some(s(&["Paper Boats · 03 Paper Boats.mp3"]))
    );
    assert_eq!(
        new_field(&p, 1, "MOOD"),
        Some(s(&["Low Tide Radio / 03 Paper Boats"]))
    );
    // Setting a text that is already there is no change; an empty text removes.
    let p = preview(
        &items,
        &[set_text("Title", " Paper Boats "), set_text("Album", "")],
    );
    assert_eq!(new_field(&p, 1, "Title"), None);
    assert_eq!(new_field(&p, 0, "Album"), Some(vec![]));
    assert_eq!(p.items[0].changes[0].old, s(&["Dağlar Dağlar"]));
    // The item is a field source of its own.
    use lorem::playlist::titleformat::format;
    assert_eq!(
        format("{album artist} / {foldername} / {codec}", &items[0]),
        "Barış Manço / Dağlar Dağlar / FLAC"
    );
}

// ---- find & replace ----

#[test]
fn find_and_replace_literal_and_regex() {
    let items = vec![
        item(
            r"C:\a.flac",
            &[
                ("Title", &["01. Paper Boats (Live)"]),
                ("Genre", &["Indie Rock", "Dream Pop", "Rock Rock"]),
            ],
        ),
        item(
            r"C:\b.flac",
            &[
                ("Title", &["02. İSTANBUL Hatırası"]),
                ("Album", &["istanbul'dan Notalar"]),
                ("Genre", &["Türk Halk Müziği"]),
            ],
        ),
    ];
    let ops = vec![
        replace(
            names(&["Title"]),
            r"^(\d+)\. (.*)$",
            "$2",
            true,
            false,
            false,
        ),
        replace(
            names(&["title", "ALBUM"]),
            "istanbul",
            "İzmir",
            false,
            true,
            true,
        ),
        replace(names(&["Genre"]), "Rock", "Pop", false, false, false),
        replace(names(&["Title"]), "PAPER", "Paper-", true, true, true),
    ];
    let p = preview(&items, &ops);
    assert!(p.op_errors.is_empty());
    assert_eq!(
        changes(&p, 0),
        pairs(&[
            ("Title", &["Paper- Boats (Live)"]),
            // Per value, first occurrence only.
            ("Genre", &["Indie Pop", "Dream Pop", "Pop Rock"]),
        ])
    );
    assert_eq!(
        changes(&p, 1),
        pairs(&[
            ("Title", &["İzmir Hatırası"]),
            ("Album", &["İzmir'dan Notalar"]),
        ])
    );
    // Every occurrence; case-sensitive literal text does not match other cases.
    let p = preview(
        &items,
        &[
            replace(names(&["Genre"]), "Rock", "Pop", false, false, true),
            replace(names(&["Title"]), "paper", "x", false, false, true),
        ],
    );
    assert_eq!(
        changes(&p, 0),
        pairs(&[("Genre", &["Indie Pop", "Dream Pop", "Pop Pop"])])
    );
    // Literal case-insensitive matching pairs the Turkish i's (İ/i, I/ı); the
    // replacement text is literal.
    let p = preview(
        &items,
        &[replace(
            Target::All,
            "HATIRASI",
            "$1 anısı",
            false,
            true,
            true,
        )],
    );
    assert_eq!(
        new_field(&p, 1, "Title"),
        Some(s(&["02. İSTANBUL $1 anısı"]))
    );
    // A regular expression over every field (numbers excluded).
    let p = preview(
        &items,
        &[replace(Target::All, r"\s*\(Live\)", "", true, false, true)],
    );
    assert_eq!(changes(&p, 0), pairs(&[("Title", &["01. Paper Boats"])]));
    assert!(p.items[1].changes.is_empty());
}

#[test]
fn regex_and_find_errors_are_surfaced() {
    let items = vec![item(r"C:\a.flac", &[("Title", &["Song"])])];
    let ops = vec![
        replace(names(&["Title"]), "(unclosed", "x", true, false, true),
        replace(names(&["Title"]), "ab[c", "x", true, false, true),
        replace(names(&["Title"]), "", "x", false, false, true),
        replace(names(&["Title"]), "", "x", true, false, true),
        replace(names(&["Title"]), "So(?=ng)", "x", true, false, true),
        replace(names(&["Title"]), "Song", "Tune", false, false, true),
    ];
    let p = preview(&items, &ops);
    let errors = op_errors(&p);
    assert_eq!(errors.len(), 5, "{errors:?}");
    match &errors[0] {
        (0, OpErrorKind::Regex(e)) => {
            assert_eq!((e.kind, e.position), (RegexErrorKind::UnclosedGroup, 0));
        }
        other => panic!("{other:?}"),
    }
    match &errors[1] {
        (1, OpErrorKind::Regex(e)) => {
            assert_eq!((e.kind, e.position), (RegexErrorKind::UnclosedClass, 2));
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(errors[2], (2, OpErrorKind::EmptyFind));
    assert_eq!(errors[3], (3, OpErrorKind::EmptyFind));
    match &errors[4] {
        (4, OpErrorKind::Regex(e)) => {
            assert_eq!((e.kind, e.position), (RegexErrorKind::Lookaround, 2));
        }
        other => panic!("{other:?}"),
    }
    assert!(p.op_errors.iter().all(|e| e.kind.skips_op()));
    assert!(p.has_errors());
    // The broken operations were skipped, the last one ran.
    assert_eq!(changes(&p, 0), pairs(&[("Title", &["Tune"])]));
    // The same errors without items.
    assert_eq!(check(&ops), p.op_errors);
}

#[test]
fn a_regex_out_of_steps_leaves_the_value_and_notes_it() {
    let long = "a".repeat(300_000);
    let items = vec![
        item(r"C:\a.flac", &[("Title", &[long.as_str()])]),
        item(r"C:\b.flac", &[("Title", &["abc"])]),
    ];
    let p = preview(
        &items,
        &[replace(
            names(&["Title"]),
            "(a|b)*c",
            "x",
            true,
            false,
            true,
        )],
    );
    assert!(p.items[0].changes.is_empty());
    assert_eq!(
        p.items[0].notes,
        vec![Note {
            op: 0,
            kind: NoteKind::RegexBudget("Title".into())
        }]
    );
    assert_eq!(changes(&p, 1), pairs(&[("Title", &["x"])]));
}

// ---- case ----

#[test]
fn title_case_english() {
    let cases = [
        ("the lord of the rings", "The Lord of the Rings"),
        ("THE END OF THE WORLD", "The End of the World"),
        ("rocky iv", "Rocky IV"),
        ("PART II: THE RETURN", "Part II: The Return"),
        ("SUPER BOWL XLVIII", "Super Bowl XLVIII"),
        ("DANCE MIX", "Dance Mix"),
        ("I WANT YOU", "I Want You"),
        ("songs of the BBC era", "Songs of the BBC Era"),
        ("AC/DC - back in black", "AC/DC - Back in Black"),
        (
            "THE BEATLES - LOVE (Remastered)",
            "The Beatles - Love (Remastered)",
        ),
        ("Back IN Black", "Back in Black"),
        ("r.e.m. live", "R.E.M. Live"),
        ("don't stop me now", "Don't Stop Me Now"),
        ("DON'T STOP", "Don't Stop"),
        ("o'brien at five o'clock", "O'Brien At Five O'clock"),
        ("rock 'n' roll", "Rock 'n' Roll"),
        ("guns n' roses", "Guns N' Roses"),
        ("McCartney's iPhone", "McCartney's iPhone"),
        ("the DJ's favourite CDs", "The DJ's Favourite CDs"),
        ("x-ray vision", "X-Ray Vision"),
        ("rock-and-roll", "Rock-and-Roll"),
        ("hello (the remix)", "Hello (The Remix)"),
        ("live - the best of", "Live - The Best Of"),
        ("'til tuesday", "'Til Tuesday"),
        ("90s kids", "90s Kids"),
        ("tHE bEST", "The Best"),
        ("  spaced   out  ", "  Spaced   Out  "),
        ("", ""),
    ];
    for (input, want) in cases {
        assert_eq!(
            change_case(input, CaseMode::Title, TextLang::English),
            want,
            "{input:?}"
        );
    }
    // English rules on Turkish text: no dotted capital.
    assert_eq!(
        change_case("istanbul", CaseMode::Title, TextLang::English),
        "Istanbul"
    );
}

#[test]
fn title_case_turkish() {
    let cases = [
        ("istanbul'da bir gece", "İstanbul'da Bir Gece"),
        ("SEVDA MI BU", "Sevda mı Bu"),
        ("ılık rüzgâr ve deniz", "Ilık Rüzgâr ve Deniz"),
        ("İSTANBUL HATIRASI İLE", "İstanbul Hatırası İle"),
        ("sen de gel", "Sen de Gel"),
        ("TRT'DE canlı yayın", "TRT'de Canlı Yayın"),
        ("ROCKY IV", "Rocky IV"),
        ("o'nun şarkısı", "O'nun Şarkısı"),
    ];
    for (input, want) in cases {
        assert_eq!(
            change_case(input, CaseMode::Title, TextLang::Turkish),
            want,
            "{input:?}"
        );
    }
    // Auto: Turkish rules where Turkish letters show, both small-word lists.
    assert_eq!(
        change_case(
            "back in black (istanbul live)",
            CaseMode::Title,
            TextLang::Auto
        ),
        "Back in Black (Istanbul Live)"
    );
    assert_eq!(
        change_case("ılık bir gece ve sen", CaseMode::Title, TextLang::Auto),
        "Ilık Bir Gece ve Sen"
    );
    assert_eq!(
        change_case(
            "back in black (İSTANBUL live)",
            CaseMode::Title,
            TextLang::Auto
        ),
        "Back in Black (İSTANBUL Live)"
    );
}

#[test]
fn upper_lower_and_sentence_case() {
    let en = TextLang::English;
    let tr = TextLang::Turkish;
    assert_eq!(change_case("don't stop", CaseMode::Upper, en), "DON'T STOP");
    assert_eq!(change_case("Don't STOP", CaseMode::Lower, en), "don't stop");
    assert_eq!(
        change_case("istanbul ışık", CaseMode::Upper, tr),
        "İSTANBUL IŞIK"
    );
    assert_eq!(change_case("IŞIK İÇİN", CaseMode::Lower, tr), "ışık için");
    // The same text with the English rules: the i's lose their identity.
    assert_eq!(
        change_case("istanbul ışık", CaseMode::Upper, en),
        "ISTANBUL IŞIK"
    );
    assert_eq!(change_case("IŞIK İÇİN", CaseMode::Lower, en), "işik için");
    // Auto picks the Turkish rules only when Turkish letters show.
    assert_eq!(change_case("ışık", CaseMode::Upper, TextLang::Auto), "IŞIK");
    assert_eq!(
        change_case("istanbul", CaseMode::Upper, TextLang::Auto),
        "ISTANBUL"
    );
    let sentence = [
        ("THE END OF THE WORLD", "The end of the world"),
        ("when i was young. i'm free", "When I was young. I'm free"),
        ("Songs Of The BBC Era", "Songs of the BBC era"),
        ("rocky iv", "Rocky IV"),
        ("r.e.m. Live At The Bbc", "R.E.M. Live at the bbc"),
        ("Paper Boats - Live Version", "Paper boats - live version"),
    ];
    for (input, want) in sentence {
        assert_eq!(
            change_case(input, CaseMode::Sentence, en),
            want,
            "{input:?}"
        );
    }
    assert_eq!(
        change_case("İSTANBUL'DA BİR GECE", CaseMode::Sentence, tr),
        "İstanbul'da bir gece"
    );
    assert_eq!(
        change_case("ışıklar sönünce. iki kişi, i harfi", CaseMode::Sentence, tr),
        "Işıklar sönünce. İki kişi, i harfi"
    );
}

#[test]
fn case_operations_work_per_value_and_skip_numbers() {
    let items = vec![item(
        r"C:\a.flac",
        &[
            ("Artist", &["barış manço", "kurtalan ekspres"]),
            ("Title", &["GÜLPEMBE"]),
            ("Genre", &["anadolu rock"]),
            ("Track number", &["3"]),
            ("MOOD", &["hüzünlü"]),
        ],
    )];
    let p = preview(
        &items,
        &[case(Target::All, CaseMode::Title, TextLang::Turkish)],
    );
    assert_eq!(
        changes(&p, 0),
        pairs(&[
            ("Artist", &["Barış Manço", "Kurtalan Ekspres"]),
            ("Title", &["Gülpembe"]),
            ("Genre", &["Anadolu Rock"]),
            ("MOOD", &["Hüzünlü"]),
        ])
    );
    let p = preview(
        &items,
        &[case(names(&["title"]), CaseMode::Lower, TextLang::Turkish)],
    );
    assert_eq!(changes(&p, 0), pairs(&[("Title", &["gülpembe"])]));
}

// ---- white space ----

#[test]
fn whitespace_cleanup() {
    assert_eq!(
        tidy("  Paper   Boats \t(Live)  ", false, false),
        "Paper Boats (Live)"
    );
    assert_eq!(tidy("Paper\u{A0}\u{A0}Boats", false, false), "Paper Boats");
    assert_eq!(tidy("\u{FEFF}Pa\u{200B}per\u{1}", false, false), "Paper");
    assert_eq!(tidy("Don’t Stop “Now”", true, false), "Don't Stop \"Now\"");
    assert_eq!(tidy("Don’t Stop “Now”", false, false), "Don’t Stop “Now”");
    assert_eq!(tidy("Don`t and Don´t", true, false), "Don't and Don't");
    assert_eq!(
        tidy("Song – Live — Remix − 2", false, true),
        "Song - Live - Remix - 2"
    );
    assert_eq!(tidy("Song – Live", false, false), "Song – Live");
    assert_eq!(
        tidy("  Line one  \n\n\n  Line   two\n\n", false, false),
        "Line one\n\nLine two"
    );
    assert_eq!(tidy("a  \r\n\r\n\r\n  b\r\n", false, false), "a\r\n\r\nb");
    assert_eq!(
        tidy("  Gülpembe   (Canlı)  ", false, false),
        "Gülpembe (Canlı)"
    );
    assert_eq!(tidy("   ", true, true), "");

    let items = vec![item(
        r"C:\a.flac",
        &[
            ("Title", &["  Gülpembe  –  Canlı "]),
            ("Artist", &["Barış  Manço", "Barış Manço "]),
            ("Comment", &["ok"]),
        ],
    )];
    let p = preview(
        &items,
        &[Op::Whitespace {
            target: Target::All,
            quotes: true,
            dashes: true,
        }],
    );
    // The two artist values become equal and merge.
    assert_eq!(
        changes(&p, 0),
        pairs(&[
            ("Artist", &["Barış Manço"]),
            ("Title", &["Gülpembe - Canlı"])
        ])
    );
}

// ---- numbering ----

fn album_items() -> Vec<Item> {
    let mk = |i: usize, album: &str, album_artist: &str, disc: &str| {
        let values: FieldValues = [
            ("Album", album),
            ("Album artist", album_artist),
            ("Disc number", disc),
        ]
        .into_iter()
        .filter(|(_, v)| !v.is_empty())
        .map(|(n, v)| (n.to_string(), vec![v.to_string()]))
        .collect();
        Item::new(format!(r"C:\Music\{i:02}.flac"), values)
    };
    vec![
        mk(1, "Low Tide Radio", "Northern Static", "1"),
        mk(2, "Low Tide Radio", "Northern Static", "1"),
        mk(3, "Low Tide Radio", "Northern Static", "2"),
        mk(4, "Low Tide Radio", "Northern Static", "2"),
        mk(5, "Dağlar Dağlar", "Barış Manço", "1"),
        mk(6, "Low Tide Radio", "Northern Static", "02"),
        mk(7, "Dağlar Dağlar", "Barış Manço", "1"),
        mk(8, "Glass Orchard", "", ""),
    ]
}

fn numbers(p: &Preview) -> Vec<(String, String)> {
    p.items
        .iter()
        .map(|i| {
            let get = |n: &str| {
                i.changes
                    .iter()
                    .find(|c| c.name == n)
                    .map(|c| c.new.join(","))
                    .unwrap_or_default()
            };
            (get("Track number"), get("Total tracks"))
        })
        .collect()
}

fn num_pairs(v: &[(&str, &str)]) -> Vec<(String, String)> {
    v.iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect()
}

#[test]
fn numbering_in_order_with_totals_and_restarts() {
    let items = album_items();
    let p = preview(
        &items,
        &[Op::Number {
            total: true,
            restart: Restart::Never,
        }],
    );
    let want: Vec<(String, String)> = (1..=8).map(|n| (n.to_string(), "8".to_string())).collect();
    assert_eq!(numbers(&p), want);
    let p = preview(
        &items,
        &[Op::Number {
            total: true,
            restart: Restart::PerAlbum,
        }],
    );
    assert_eq!(
        numbers(&p),
        num_pairs(&[
            ("1", "5"),
            ("2", "5"),
            ("3", "5"),
            ("4", "5"),
            ("1", "2"),
            ("5", "5"),
            ("2", "2"),
            ("1", "1"),
        ])
    );
    let p = preview(
        &items,
        &[Op::Number {
            total: true,
            restart: Restart::PerDisc,
        }],
    );
    // Disc "02" is disc 2.
    assert_eq!(
        numbers(&p),
        num_pairs(&[
            ("1", "2"),
            ("2", "2"),
            ("1", "3"),
            ("2", "3"),
            ("1", "2"),
            ("3", "3"),
            ("2", "2"),
            ("1", "1"),
        ])
    );
    // Without totals only the numbers change; numbers already right are no change,
    // padded ones lose the padding.
    let items = vec![
        item(
            r"C:\1.flac",
            &[("Track number", &["1"]), ("Total tracks", &["9"])],
        ),
        item(r"C:\2.flac", &[("Track number", &["02"])]),
        item(r"C:\3.flac", &[]),
    ];
    let p = preview(
        &items,
        &[Op::Number {
            total: false,
            restart: Restart::Never,
        }],
    );
    assert!(p.items[0].changes.is_empty());
    assert_eq!(changes(&p, 1), pairs(&[("Track number", &["2"])]));
    assert_eq!(p.items[1].changes[0].old, s(&["02"]));
    assert_eq!(changes(&p, 2), pairs(&[("Track number", &["3"])]));
}

// ---- from file name ----

#[test]
fn fields_from_file_names() {
    let items = vec![
        item(
            r"C:\Müzik\Barış Manço\Dağlar Dağlar\CD1\03 - Gülpembe.flac",
            &[("Title", &["eski"])],
        ),
        item(
            r"D:\Music\Northern Static\Low Tide Radio\CD2\11 - Harbour Lights.mp3",
            &[],
        ),
        item(r"D:\Music\Loose\Some File.mp3", &[("Title", &["Keep"])]),
    ];
    let ops = vec![Op::FromFileName {
        pattern: r"%album artist%\%album%\CD%discnumber%\%tracknumber% - %title%".into(),
    }];
    let p = preview(&items, &ops);
    assert!(p.op_errors.is_empty());
    assert_eq!(
        changes(&p, 0),
        pairs(&[
            ("Title", &["Gülpembe"]),
            ("Album", &["Dağlar Dağlar"]),
            ("Track number", &["3"]),
            ("Album artist", &["Barış Manço"]),
            ("Disc number", &["1"]),
        ])
    );
    assert_eq!(
        changes(&p, 1),
        pairs(&[
            ("Title", &["Harbour Lights"]),
            ("Album", &["Low Tide Radio"]),
            ("Track number", &["11"]),
            ("Album artist", &["Northern Static"]),
            ("Disc number", &["2"]),
        ])
    );
    assert!(p.items[2].changes.is_empty());
    assert_eq!(
        p.items[2].notes,
        vec![Note {
            op: 0,
            kind: NoteKind::NoMatch
        }]
    );
    // A multi-value field takes `;`-separated values from the name.
    let items = vec![item(
        r"C:\x\Barış Manço; Kurtalan Ekspres - Gülpembe.flac",
        &[],
    )];
    let p = preview(
        &items,
        &[Op::FromFileName {
            pattern: "%artist% - %title%".into(),
        }],
    );
    assert_eq!(
        changes(&p, 0),
        pairs(&[
            ("Artist", &["Barış Manço", "Kurtalan Ekspres"]),
            ("Title", &["Gülpembe"]),
        ])
    );
    // Pattern errors.
    let p = preview(
        &items,
        &[
            Op::FromFileName {
                pattern: "%artist% - %bpm%".into(),
            },
            Op::FromFileName {
                pattern: "%artist%%title%".into(),
            },
        ],
    );
    assert_eq!(
        op_errors(&p),
        vec![
            (
                0,
                OpErrorKind::Pattern(PatternError::UnknownField("bpm".into()))
            ),
            (1, OpErrorKind::Pattern(PatternError::AdjacentFields)),
        ]
    );
    assert!(p.items[0].changes.is_empty());
}

// ---- copy, swap, remove, values ----

#[test]
fn copy_swap_remove_and_values() {
    let items = vec![item(
        r"C:\a.flac",
        &[
            ("Artist", &["Barış Manço", "Kurtalan Ekspres"]),
            ("Title", &["Gülpembe"]),
            ("Genre", &["Anadolu Rock", "rock"]),
            ("MOOD", &["Hüzünlü"]),
            ("Comment", &["x"]),
            ("Composer", &["Barış Manço"]),
        ],
    )];
    let ops = vec![
        Op::Copy {
            from: "artist".into(),
            to: "ALBUMARTIST".into(),
            only_if_empty: true,
        },
        Op::Copy {
            from: "Artist".into(),
            to: "Comment".into(),
            only_if_empty: false,
        },
        Op::Swap {
            a: "Title".into(),
            b: "mood".into(),
        },
        Op::Remove {
            fields: s(&["Composer"]),
        },
        Op::AddValue {
            field: "Genre".into(),
            value: " Psychedelic ".into(),
        },
        Op::AddValue {
            field: "Genre".into(),
            value: "ANADOLU ROCK".into(),
        },
        Op::RemoveValue {
            field: "Genre".into(),
            value: "ROCK".into(),
        },
    ];
    let p = preview(&items, &ops);
    assert!(p.op_errors.is_empty());
    assert_eq!(
        changes(&p, 0),
        pairs(&[
            ("Title", &["Hüzünlü"]),
            ("Genre", &["Anadolu Rock", "Psychedelic"]),
            ("Album artist", &["Barış Manço", "Kurtalan Ekspres"]),
            ("Composer", &[]),
            ("Comment", &["Barış Manço; Kurtalan Ekspres"]),
            ("MOOD", &["Gülpembe"]),
        ])
    );
    // `only_if_empty` keeps a field that has values.
    let p = preview(
        &items,
        &[Op::Copy {
            from: "Title".into(),
            to: "Comment".into(),
            only_if_empty: true,
        }],
    );
    assert!(p.items[0].changes.is_empty());
    // Copying an empty field changes nothing (it does not clear the target).
    let p = preview(
        &items,
        &[Op::Copy {
            from: "Date".into(),
            to: "Comment".into(),
            only_if_empty: false,
        }],
    );
    assert!(p.items[0].changes.is_empty());
    // A single value copied into a multi-value field is split on `;`.
    let items = vec![item(
        r"C:\b.flac",
        &[("Title", &["Rock; Pop"]), ("Genre", &["Türk Sanat Müziği"])],
    )];
    let p = preview(
        &items,
        &[
            Op::RemoveValue {
                field: "Genre".into(),
                value: "TÜRK SANAT MÜZİĞİ".into(),
            },
            Op::Copy {
                from: "Title".into(),
                to: "Genre".into(),
                only_if_empty: true,
            },
        ],
    );
    assert_eq!(changes(&p, 0), pairs(&[("Genre", &["Rock", "Pop"])]));
}

#[test]
fn copy_swap_remove_and_value_errors() {
    let ops = vec![
        Op::AddValue {
            field: "Title".into(),
            value: "x".into(),
        },
        Op::Copy {
            from: "Artist".into(),
            to: "ARTIST".into(),
            only_if_empty: false,
        },
        Op::Swap {
            a: "Title".into(),
            b: "LYRICS".into(),
        },
        Op::Remove { fields: vec![] },
        Op::AddValue {
            field: "Genre".into(),
            value: "  ".into(),
        },
        Op::RemoveValue {
            field: "Genre".into(),
            value: String::new(),
        },
        Op::Split {
            field: "Title".into(),
            separator: String::new(),
            left: "Artist".into(),
            right: "Title".into(),
        },
        Op::Split {
            field: "Title".into(),
            separator: " - ".into(),
            left: "Title".into(),
            right: "title".into(),
        },
    ];
    assert_eq!(
        check(&ops)
            .into_iter()
            .map(|e| (e.op, e.kind))
            .collect::<Vec<_>>(),
        vec![
            (0, OpErrorKind::NotMultiValue("Title".into())),
            (1, OpErrorKind::SameField("Artist".into())),
            (2, OpErrorKind::InvalidField("LYRICS".into())),
            (3, OpErrorKind::NoFields),
            (4, OpErrorKind::EmptyValue),
            (5, OpErrorKind::EmptyValue),
            (6, OpErrorKind::EmptySeparator),
            (7, OpErrorKind::SameField("Title".into())),
        ]
    );
}

// ---- split and feat ----

#[test]
fn split_a_field_into_two() {
    let items = vec![
        item(
            r"C:\a.flac",
            &[("Title", &["Northern Static - Harbour Lights"])],
        ),
        item(
            r"C:\b.flac",
            &[
                ("Title", &["Barış Manço - Gülpembe - Canlı"]),
                ("Artist", &["Bilinmeyen"]),
            ],
        ),
        item(r"C:\c.flac", &[("Title", &["Harbour Lights"])]),
        item(r"C:\d.flac", &[("Title", &["- Intro"])]),
        item(r"C:\e.flac", &[]),
    ];
    let p = preview(
        &items,
        &[Op::Split {
            field: "Title".into(),
            separator: " - ".into(),
            left: "Artist".into(),
            right: "Title".into(),
        }],
    );
    assert!(p.op_errors.is_empty());
    assert_eq!(
        changes(&p, 0),
        pairs(&[
            ("Artist", &["Northern Static"]),
            ("Title", &["Harbour Lights"]),
        ])
    );
    // The first separator splits.
    assert_eq!(
        changes(&p, 1),
        pairs(&[
            ("Artist", &["Barış Manço"]),
            ("Title", &["Gülpembe - Canlı"])
        ])
    );
    let no_sep = vec![Note {
        op: 0,
        kind: NoteKind::NoSeparator,
    }];
    assert!(p.items[2].changes.is_empty());
    assert_eq!(p.items[2].notes, no_sep);
    assert!(p.items[3].changes.is_empty());
    assert_eq!(p.items[3].notes, no_sep);
    // An empty field is simply left alone.
    assert!(p.items[4].notes.is_empty() && p.items[4].changes.is_empty());
}

#[test]
fn featured_artists_move_between_title_and_artist() {
    let items = vec![
        item(
            r"C:\0.flac",
            &[
                ("Artist", &["Northern Static"]),
                ("Title", &["Harbour Lights (feat. Mara Velden)"]),
            ],
        ),
        item(
            r"C:\1.flac",
            &[
                ("Artist", &["Sezen Aksu"]),
                ("Title", &["Yalnızlık Senfonisi ft. Tarkan - Canlı"]),
            ],
        ),
        item(
            r"C:\2.flac",
            &[
                ("Artist", &["Sezen Aksu feat. Tarkan"]),
                ("Title", &["Yalnızlık Senfonisi [Feat. TARKAN]"]),
            ],
        ),
        item(
            r"C:\3.flac",
            &[("Title", &["Gülpembe (feat. Kurtalan Ekspres)"])],
        ),
        item(
            r"C:\4.flac",
            &[
                ("Artist", &["Halvard Trio"]),
                ("Title", &["Defeat the Feather"]),
            ],
        ),
        item(
            r"C:\5.flac",
            &[
                ("Artist", &["Edwyn Collins"]),
                ("Title", &["Gone (feat. Ed)"]),
            ],
        ),
    ];
    let p = preview(&items, &[Op::Feat(Feat::TitleToArtist { as_value: false })]);
    // A name inside a longer one is not a credit already there.
    assert_eq!(
        changes(&p, 5),
        pairs(&[
            ("Artist", &["Edwyn Collins feat. Ed"]),
            ("Title", &["Gone"]),
        ])
    );
    assert_eq!(
        changes(&p, 0),
        pairs(&[
            ("Artist", &["Northern Static feat. Mara Velden"]),
            ("Title", &["Harbour Lights"]),
        ])
    );
    assert_eq!(
        changes(&p, 1),
        pairs(&[
            ("Artist", &["Sezen Aksu feat. Tarkan"]),
            ("Title", &["Yalnızlık Senfonisi - Canlı"]),
        ])
    );
    // Already credited: only the title changes.
    assert_eq!(
        changes(&p, 2),
        pairs(&[("Title", &["Yalnızlık Senfonisi"])])
    );
    // No artist to attach to; no credit at all.
    assert!(p.items[3].changes.is_empty());
    assert!(p.items[4].changes.is_empty());
    // As a value of its own.
    let p = preview(&items, &[Op::Feat(Feat::TitleToArtist { as_value: true })]);
    assert_eq!(
        changes(&p, 0),
        pairs(&[
            ("Artist", &["Northern Static", "Mara Velden"]),
            ("Title", &["Harbour Lights"]),
        ])
    );

    let items = vec![
        item(
            r"C:\0.flac",
            &[
                ("Artist", &["Barış Manço featuring Kurtalan Ekspres"]),
                ("Title", &["Gülpembe"]),
            ],
        ),
        item(
            r"C:\1.flac",
            &[
                ("Artist", &["Mara Velden ft. Ilse Corva"]),
                ("Title", &["Apogee (feat. Ilse Corva)"]),
            ],
        ),
        item(
            r"C:\2.flac",
            &[
                ("Artist", &["Mara Velden ft. Ilse Corva"]),
                ("Title", &["Apogee (feat. Someone)"]),
            ],
        ),
        item(
            r"C:\3.flac",
            &[
                ("Artist", &["Halvard Trio", "Sela Moor (feat. Aster Lane)"]),
                ("Title", &["Lantern"]),
            ],
        ),
        item(
            r"C:\4.flac",
            &[
                ("Artist", &["Sela Moor feat. Ed"]),
                ("Title", &["Lantern (feat. Edwyn)"]),
            ],
        ),
    ];
    let p = preview(&items, &[Op::Feat(Feat::ArtistToTitle)]);
    // The title credits someone else ("Ed" is not "Edwyn"): left alone.
    assert!(p.items[4].changes.is_empty());
    assert_eq!(
        changes(&p, 0),
        pairs(&[
            ("Artist", &["Barış Manço"]),
            ("Title", &["Gülpembe (feat. Kurtalan Ekspres)"]),
        ])
    );
    assert_eq!(changes(&p, 1), pairs(&[("Artist", &["Mara Velden"])]));
    assert!(p.items[2].changes.is_empty());
    assert_eq!(
        changes(&p, 3),
        pairs(&[
            ("Artist", &["Halvard Trio", "Sela Moor"]),
            ("Title", &["Lantern (feat. Aster Lane)"]),
        ])
    );
}

// ---- order, multi-value ----

#[test]
fn operations_depend_on_their_order() {
    let items = vec![item(r"C:\07 Song.flac", &[("Title", &["the end"])])];
    let title_case = case(names(&["Title"]), CaseMode::Title, TextLang::English);
    let the_to_a = replace(names(&["Title"]), "The", "A", false, false, false);
    let p = preview(&items, &[title_case.clone(), the_to_a.clone()]);
    assert_eq!(changes(&p, 0), pairs(&[("Title", &["A End"])]));
    let p = preview(&items, &[the_to_a, title_case]);
    assert_eq!(changes(&p, 0), pairs(&[("Title", &["The End"])]));

    // Templates see the values of the moment they run.
    let set_title = set_text("Title", "Harbour Lights");
    let comment = set_template("Comment", "{title}!");
    let p = preview(&items, &[set_title.clone(), comment.clone()]);
    assert_eq!(new_field(&p, 0, "Comment"), Some(s(&["Harbour Lights!"])));
    let p = preview(&items, &[comment, set_title]);
    assert_eq!(new_field(&p, 0, "Comment"), Some(s(&["the end!"])));

    // Numbering, then a template using the new number; and the other way round.
    let number = Op::Number {
        total: false,
        restart: Restart::Never,
    };
    let prefix = set_template("Title", "{tracknumber:pad(2)}. {title}");
    let p = preview(&items, &[number.clone(), prefix.clone()]);
    assert_eq!(new_field(&p, 0, "Title"), Some(s(&["01. the end"])));
    let p = preview(&items, &[prefix, number]);
    assert_eq!(new_field(&p, 0, "Title"), Some(s(&[". the end"])));

    // A later operation can undo an earlier one: no change is left.
    let p = preview(
        &items,
        &[
            set_text("Title", "x"),
            set_text("Title", "the end"),
            set_text("Comment", "c"),
            Op::Remove {
                fields: s(&["comment"]),
            },
        ],
    );
    assert!(p.items[0].changes.is_empty());
}

#[test]
fn multi_value_fields_are_edited_value_by_value() {
    let items = vec![item(
        r"C:\a.flac",
        &[
            ("Artist", &["Mara Velden", "Northern Static"]),
            ("Genre", &["Rock", "Hard Rock", "Pop"]),
            ("Composer", &["Pop"]),
        ],
    )];
    let p = preview(
        &items,
        &[
            replace(
                names(&["Artist"]),
                r"^(\w+) (\w+)$",
                "$2, $1",
                true,
                false,
                true,
            ),
            replace(names(&["Genre"]), "Hard ", "", false, false, true),
            replace(
                names(&["Genre", "Composer"]),
                "^Pop$",
                "",
                true,
                false,
                true,
            ),
            case(names(&["Artist"]), CaseMode::Upper, TextLang::English),
        ],
    );
    assert_eq!(
        changes(&p, 0),
        pairs(&[
            ("Artist", &["VELDEN, MARA", "STATIC, NORTHERN"]),
            // "Hard Rock" became a second "Rock" (merged) and "Pop" became empty.
            ("Genre", &["Rock"]),
            // Its only value became empty: the field is removed.
            ("Composer", &[]),
        ])
    );
    let plan = p.plan();
    assert_eq!(
        plan.edits[0].1[2],
        Edit::Remove {
            name: "Composer".into()
        }
    );
}

// ---- validation ----

#[test]
fn validation_of_names_numbers_and_read_only_files() {
    let mut read_only = item(r"C:\a.dsf", &[("Title", &["x"])]);
    read_only.read_only = true;
    let mut odd = item(r"C:\b.flac", &[("Title", &["Intro"])]);
    // Built by hand: a key the writer would refuse.
    odd.fields.insert("A=B".into(), s(&["v"]));
    let items = vec![
        item(
            r"C:\c.flac",
            &[("Title", &["Intro"]), ("Disc number", &["1"])],
        ),
        read_only,
        odd,
    ];
    let ops = vec![
        set_text("A=B", "x"),
        set_text("Track number", "3a"),
        set_text("Total tracks", "1234567890"),
        set_text("Total discs", "002"),
        case(names(&["lyrics"]), CaseMode::Upper, TextLang::English),
        Op::Replace {
            target: Target::Fields(vec![]),
            find: "x".into(),
            with: "y".into(),
            regex: false,
            ignore_case: false,
            all: true,
        },
        set_template("Comment", "{title"),
        case(Target::All, CaseMode::Upper, TextLang::English),
    ];
    let p = preview(&items, &ops);
    assert_eq!(
        op_errors(&p),
        vec![
            (0, OpErrorKind::InvalidField("A=B".into())),
            (4, OpErrorKind::InvalidField("lyrics".into())),
            (5, OpErrorKind::NoFields),
            (
                6,
                OpErrorKind::Template(Problem {
                    pos: 0,
                    kind: ProblemKind::UnclosedBrace
                })
            ),
        ]
    );
    assert!(!OpErrorKind::Template(Problem {
        pos: 0,
        kind: ProblemKind::UnclosedBrace
    })
    .skips_op());
    let get = |i: usize, name: &str| {
        p.items[i]
            .changes
            .iter()
            .find(|c| c.name == name)
            .map(|c| (c.new.clone(), c.error))
    };
    // Target::All leaves the number fields alone.
    assert_eq!(
        get(0, "Track number"),
        Some((s(&["3a"]), Some(ChangeError::MustBeNumber)))
    );
    assert_eq!(
        get(0, "Total tracks"),
        Some((s(&["1234567890"]), Some(ChangeError::MustBeNumber)))
    );
    assert_eq!(get(0, "Total discs"), Some((s(&["2"]), None)));
    // The template problem is a warning: its literal text was used (and upper-cased).
    assert_eq!(get(0, "Comment"), Some((s(&["{TITLE"]), None)));
    assert_eq!(get(0, "Title"), Some((s(&["INTRO"]), None)));
    assert!(p.items[1]
        .changes
        .iter()
        .all(|c| c.error == Some(ChangeError::ReadOnly)));
    assert_eq!(
        get(2, "A=B"),
        Some((s(&["V"]), Some(ChangeError::InvalidName)))
    );
    assert!(p.has_errors());
    let plan = p.plan();
    assert!(plan.edits.iter().all(|(path, _)| path != r"C:\a.dsf"));
    assert!(plan
        .skipped
        .iter()
        .any(|(path, field, e)| path == r"C:\c.flac"
            && field == "Track number"
            && *e == ChangeError::MustBeNumber));
    assert!(plan
        .skipped
        .iter()
        .any(|(path, field, e)| path == r"C:\b.flac"
            && field == "A=B"
            && *e == ChangeError::InvalidName));
    // Item::new makes names canonical and drops invalid ones.
    let it = item(
        r"C:\d.flac",
        &[
            ("ARTIST", &["A"]),
            ("album_artist", &["B"]),
            ("tracknumber", &["3"]),
            ("mood", &["x", " "]),
            ("A=B", &["y"]),
            ("lyrics", &["la la"]),
        ],
    );
    let want: FieldValues = [
        ("Artist", s(&["A"])),
        ("Album artist", s(&["B"])),
        ("Track number", s(&["3"])),
        ("MOOD", s(&["x"])),
    ]
    .into_iter()
    .map(|(n, v)| (n.to_string(), v))
    .collect();
    assert_eq!(it.fields, want);
}

/// Deterministic xorshift.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn coin(&mut self) -> bool {
        self.next() & 1 == 1
    }

    fn pick<'a>(&mut self, v: &[&'a str]) -> &'a str {
        v[(self.next() % v.len() as u64) as usize]
    }
}

#[test]
fn preview_never_panics_on_random_operations() {
    let words = [
        "", " ", "a", "İ", "ı", "feat.", "ft. X", "(", ")", "[", "]", "-", " - ", ";", "'", "’",
        "\u{200B}", "\n", "\r\n", "{", "}", "%", "$1", "\\", "*", "?", "I", "IV", "o'", "ß", "Dağ",
        "MIX", "R.E.M.", "\u{A0}", "0", "07", "xxx", "é", "\u{301}", "🎵",
    ];
    let fields_ = [
        "Title",
        "Artist",
        "Album",
        "Genre",
        "Track number",
        "Disc number",
        "Comment",
        "MOOD",
        "A=B",
        "",
    ];
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let text = |rng: &mut Rng| {
        let n = (rng.next() % 6) as usize;
        (0..n).map(|_| rng.pick(&words)).collect::<String>()
    };
    for round in 0..300 {
        let items: Vec<Item> = (0..4)
            .map(|i| {
                let mut f = FieldValues::new();
                for _ in 0..(rng.next() % 5) {
                    let name = rng.pick(&fields_).to_string();
                    let values = (0..(rng.next() % 3)).map(|_| text(&mut rng)).collect();
                    f.insert(name, values);
                }
                Item {
                    path: format!(r"C:\{}\{} - {}.flac", text(&mut rng), i, text(&mut rng)),
                    fields: f,
                    ..Item::default()
                }
            })
            .collect();
        let mut ops = Vec::new();
        for _ in 0..(1 + rng.next() % 5) {
            let field = rng.pick(&fields_).to_string();
            let other = rng.pick(&fields_).to_string();
            let target = if rng.next() % 3 == 1 {
                Target::All
            } else {
                Target::Fields(vec![field.clone()])
            };
            let op = match rng.next() % 13 {
                0 => set_template(&field, &text(&mut rng)),
                1 => set_text(&field, &text(&mut rng)),
                2 => replace(
                    target,
                    &text(&mut rng),
                    &text(&mut rng),
                    rng.coin(),
                    rng.coin(),
                    rng.coin(),
                ),
                3 => case(
                    target,
                    [
                        CaseMode::Title,
                        CaseMode::Upper,
                        CaseMode::Lower,
                        CaseMode::Sentence,
                    ][(rng.next() % 4) as usize],
                    [TextLang::English, TextLang::Turkish, TextLang::Auto]
                        [(rng.next() % 3) as usize],
                ),
                4 => Op::Whitespace {
                    target,
                    quotes: true,
                    dashes: rng.coin(),
                },
                5 => Op::Number {
                    total: rng.coin(),
                    restart: [Restart::Never, Restart::PerDisc, Restart::PerAlbum]
                        [(rng.next() % 3) as usize],
                },
                6 => Op::FromFileName {
                    pattern: format!("%{field}% - {}", text(&mut rng)),
                },
                7 => Op::Copy {
                    from: field,
                    to: other,
                    only_if_empty: rng.coin(),
                },
                8 => Op::Swap { a: field, b: other },
                9 => Op::AddValue {
                    field,
                    value: text(&mut rng),
                },
                10 => Op::RemoveValue {
                    field,
                    value: text(&mut rng),
                },
                11 => Op::Split {
                    field,
                    separator: text(&mut rng),
                    left: other,
                    right: rng.pick(&fields_).to_string(),
                },
                _ => Op::Feat(if rng.coin() {
                    Feat::ArtistToTitle
                } else {
                    Feat::TitleToArtist {
                        as_value: rng.coin(),
                    }
                }),
            };
            ops.push(op);
        }
        let p = preview(&items, &ops);
        assert_eq!(p.items.len(), items.len(), "round {round}");
        for (it, ip) in items.iter().zip(&p.items) {
            for c in &ip.changes {
                assert_ne!(c.old, c.new, "round {round}: {ops:?}");
                assert_eq!(
                    it.fields.get(&c.name).cloned().unwrap_or_default(),
                    c.old,
                    "round {round}"
                );
                assert!(c.new.iter().all(|v| !v.is_empty() && v.trim() == v));
            }
        }
        let plan = p.plan();
        assert!(plan.edits.len() <= items.len());
    }
}

// ---- edits ----

#[test]
fn plans_hold_only_changed_fields_and_their_inverse() {
    let items = vec![
        item(
            r"C:\a.flac",
            &[
                ("Title", &["a"]),
                ("Comment", &["c"]),
                ("Track number", &["A1"]),
                ("Genre", &["x"]),
            ],
        ),
        item(r"C:\b.flac", &[("Title", &["b"]), ("Genre", &["x"])]),
    ];
    let ops = vec![
        Op::Set {
            field: "Title".into(),
            value: Value::Text("b".into()),
            only_if_empty: false,
        },
        Op::Remove {
            fields: s(&["Comment"]),
        },
        Op::Number {
            total: false,
            restart: Restart::Never,
        },
        set_text("Genre", "x"),
        set_text("Disc number", "one"),
    ];
    let p = preview(&items, &ops);
    assert_eq!(p.changed_items(), 2);
    assert_eq!(p.change_count(), 6);
    let plan = p.plan();
    let set = |n: &str, v: &[&str]| Edit::Set {
        name: n.into(),
        values: s(v),
    };
    let remove = |n: &str| Edit::Remove { name: n.into() };
    assert_eq!(
        plan.edits,
        vec![
            (
                r"C:\a.flac".to_string(),
                vec![
                    set("Title", &["b"]),
                    set("Track number", &["1"]),
                    remove("Comment")
                ]
            ),
            (r"C:\b.flac".to_string(), vec![set("Track number", &["2"])]),
        ]
    );
    // "A1" cannot be written back: undo leaves that field changed.
    assert_eq!(
        plan.undo,
        vec![
            (
                r"C:\a.flac".to_string(),
                vec![set("Title", &["a"]), set("Comment", &["c"])]
            ),
            (r"C:\b.flac".to_string(), vec![remove("Track number")]),
        ]
    );
    assert_eq!(
        plan.lossy_undo,
        vec![(r"C:\a.flac".to_string(), "Track number".to_string())]
    );
    assert_eq!(
        plan.skipped,
        vec![
            (
                r"C:\a.flac".to_string(),
                "Disc number".to_string(),
                ChangeError::MustBeNumber
            ),
            (
                r"C:\b.flac".to_string(),
                "Disc number".to_string(),
                ChangeError::MustBeNumber
            ),
        ]
    );
    // Nothing to do: an empty plan.
    let p = preview(&items, &[set_text("Genre", "x")]);
    assert_eq!(p.plan(), Default::default());
    assert!(!p.has_errors());
    let p = preview(&items, &[]);
    assert_eq!(p.change_count(), 0);
    assert_eq!(p.op_errors, Vec::<OpError>::new());
}

// ---- real files ----

struct Temp(PathBuf);

impl Temp {
    fn new(name: &str) -> Temp {
        let dir = std::env::temp_dir().join(format!("lorem-bulk-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        Temp(dir)
    }

    fn path(&self, file: &str) -> PathBuf {
        self.0.join(file)
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn read_item(path: &Path) -> Item {
    let f = fields::read_fields(path).expect("read fields");
    Item::from_fields(path.to_string_lossy(), &f)
}

/// The field values an item has after its changes.
fn after(item: &Item, p: &Preview, i: usize) -> FieldValues {
    let mut f = item.fields.clone();
    for c in &p.items[i].changes {
        if c.new.is_empty() {
            f.remove(&c.name);
        } else {
            f.insert(c.name.clone(), c.new.clone());
        }
    }
    f
}

fn write_batch(batch: &[(String, Vec<Edit>)]) {
    for (path, edits) in batch {
        write::write(Path::new(path), edits).unwrap_or_else(|e| panic!("{path}: {e}"));
    }
}

#[test]
fn edits_and_undo_round_trip_on_real_files() {
    let tmp = Temp::new("undo");
    let flac = tmp.path("01 gülpembe.flac");
    let mp3 = tmp.path("02 gülpembe.mp3");
    fixtures::write_flac(&flac, 44_100, 2, Pcm::I16, &sweep(44_100, 2, 4_410, 0.5)).expect("flac");
    fixtures::write_mp3_silent(&mp3, 2, 40).expect("mp3");
    let initial = |title: &str| {
        vec![
            Edit::Set {
                name: "Artist".into(),
                values: s(&["Barış Manço", "Kurtalan Ekspres"]),
            },
            Edit::Set {
                name: "Title".into(),
                values: s(&[title]),
            },
            Edit::Set {
                name: "Album".into(),
                values: s(&["dağlar dağlar"]),
            },
            Edit::Set {
                name: "Genre".into(),
                values: s(&["Anadolu Rock", "Rock"]),
            },
            Edit::Set {
                name: "Track number".into(),
                values: s(&["7"]),
            },
            Edit::Set {
                name: "Comment".into(),
                values: s(&["eski yorum"]),
            },
            Edit::Set {
                name: "MOOD".into(),
                values: s(&["Hüzünlü"]),
            },
        ]
    };
    write::write(
        &flac,
        &initial("barış manço - gülpembe (feat. kurtalan ekspres)"),
    )
    .expect("tag flac");
    write::write(&mp3, &initial("barış manço - ışıklı yol")).expect("tag mp3");
    let items = vec![read_item(&flac), read_item(&mp3)];
    assert_eq!(items[0].fields.get("MOOD"), Some(&s(&["Hüzünlü"])));
    let original: Vec<FieldValues> = items.iter().map(|i| i.fields.clone()).collect();

    let ops = vec![
        Op::Feat(Feat::TitleToArtist { as_value: true }),
        Op::Split {
            field: "Title".into(),
            separator: " - ".into(),
            left: "Album artist".into(),
            right: "Title".into(),
        },
        case(
            names(&["Title", "Album artist", "Album"]),
            CaseMode::Title,
            TextLang::Turkish,
        ),
        Op::Number {
            total: true,
            restart: Restart::Never,
        },
        Op::RemoveValue {
            field: "Genre".into(),
            value: "rock".into(),
        },
        Op::Remove {
            fields: s(&["mood", "Comment"]),
        },
        set_template("Date", "{date|\"1975\"}"),
    ];
    let p = preview(&items, &ops);
    assert!(!p.has_errors(), "{p:?}");
    assert_eq!(
        changes(&p, 0),
        pairs(&[
            ("Title", &["Gülpembe"]),
            ("Album", &["Dağlar Dağlar"]),
            ("Date", &["1975"]),
            ("Genre", &["Anadolu Rock"]),
            ("Track number", &["1"]),
            ("Total tracks", &["2"]),
            ("Album artist", &["Barış Manço"]),
            ("Comment", &[]),
            ("MOOD", &[]),
        ])
    );
    assert_eq!(new_field(&p, 1, "Title"), Some(s(&["Işıklı Yol"])));
    let plan = p.plan();
    assert!(plan.skipped.is_empty() && plan.lossy_undo.is_empty());
    assert_eq!(plan.edits.len(), 2);

    write_batch(&plan.edits);
    for (i, path) in [&flac, &mp3].into_iter().enumerate() {
        let back = read_item(path);
        assert_eq!(back.fields, after(&items[i], &p, i), "{}", path.display());
    }

    write_batch(&plan.undo);
    for (i, path) in [&flac, &mp3].into_iter().enumerate() {
        let back = read_item(path);
        assert_eq!(back.fields, original[i], "undo {}", path.display());
    }
    // Previewing the restored files again gives the same changes.
    let again = vec![read_item(&flac), read_item(&mp3)];
    assert_eq!(preview(&again, &ops), p);
}

// ---- performance ----

#[test]
#[ignore = "benchmark: cargo test --release --test bulk_tags -- --ignored --nocapture"]
fn benchmark_preview_10k_items_5_operations() {
    let items: Vec<Item> = (0..10_000)
        .map(|i| {
            let (a, b, t) = (i % 97, i % 1000, i % 12 + 1);
            let mut f = FieldValues::new();
            let mut put = |n: &str, v: &[String]| {
                f.insert(n.to_string(), v.to_vec());
            };
            put("Artist", &[format!("artist name {a}")]);
            put("Album artist", &[format!("artist name {a}")]);
            put("Album", &[format!("the album of number {b}")]);
            put("Title", &[format!("  some   title number {i} (live)  ")]);
            put("Genre", &["indie rock".into(), "dream pop".into()]);
            put("Date", &["2019".into()]);
            put("Track number", &[t.to_string()]);
            put("Disc number", &["1".into()]);
            put("Comment", &[format!("comment {i}")]);
            put("MOOD", &["calm".into()]);
            Item {
                path: format!(r"D:\Music\Artist {a}\Album {b}\{t:02} - Title {i}.flac"),
                fields: f,
                ..Item::default()
            }
        })
        .collect();
    let ops = vec![
        set_template("Comment", "{artist} – {album} [{date}]"),
        replace(names(&["Title"]), r"\s*\(live\)\s*$", "", true, true, true),
        case(
            names(&["Title", "Album"]),
            CaseMode::Title,
            TextLang::English,
        ),
        Op::Whitespace {
            target: Target::All,
            quotes: true,
            dashes: true,
        },
        Op::Number {
            total: true,
            restart: Restart::PerAlbum,
        },
    ];
    let mut times = Vec::new();
    let mut changed = 0;
    for _ in 0..7 {
        let start = std::time::Instant::now();
        let p = preview(&items, &ops);
        times.push(start.elapsed());
        changed = p.change_count();
        std::hint::black_box(&p);
    }
    times.sort();
    let median = times[times.len() / 2];
    let plan_start = std::time::Instant::now();
    let plan = preview(&items, &ops).plan();
    let with_plan = plan_start.elapsed();
    println!(
        "{} build: preview of 10 000 items × 5 operations: median {:.1} ms (min {:.1}, max {:.1}); \
         {changed} changes; preview + plan {:.1} ms ({} files)",
        if cfg!(debug_assertions) { "debug" } else { "release" },
        median.as_secs_f64() * 1e3,
        times[0].as_secs_f64() * 1e3,
        times[times.len() - 1].as_secs_f64() * 1e3,
        with_plan.as_secs_f64() * 1e3,
        plan.edits.len(),
    );
    if !cfg!(debug_assertions) {
        assert!(median.as_millis() < 200, "{median:?}");
    }
}
