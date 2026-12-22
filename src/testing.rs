//! A tiny deterministic generator for property tests, so the randomized suites
//! need no extra dependency and every failure reproduces from its seed.

pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }

    pub fn next_u64(&mut self) -> u64 {
        // xorshift64*
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// Uniform-enough value in `0..n`; zero when `n` is zero.
    pub fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else {
            (self.next_u64() >> 32) as usize % n
        }
    }

    pub fn pick<'t, T: ?Sized>(&mut self, items: &[&'t T]) -> &'t T {
        items[self.below(items.len())]
    }
}

// Generators for programs and inputs. They share a small alphabet so that
// patterns match often, and favour newlines, empty lines, multi-byte and
// invalid characters, which is where line handling goes wrong.

pub fn input(rng: &mut Rng) -> Vec<u8> {
    let pieces: [&[u8]; 22] = [
        b"\n",
        b"\n",
        b"\n",
        b"\r\n",
        b" ",
        b" ",
        b"\t",
        b"a",
        b"b",
        b"aa",
        b"ab",
        b"X",
        b"1",
        b"42",
        b"(",
        b")",
        b"{a}",
        b"[",
        b"\xc3\xa9",
        b"\xff",
        b"\0",
        b",",
    ];
    let mut text = Vec::new();
    for _ in 0..rng.below(24) {
        text.extend_from_slice(rng.pick(&pieces));
    }
    text
}

/// A valid regex without `/`.
pub fn regex(rng: &mut Rng) -> String {
    let atoms = [
        "a", "b", "ab", "X", ".", "[ab]", "[^a]", r"\d", r"\w", r"\s", "é", "(a|b)", "(ab)?",
        r"\n", "a|ab", r"\(", " ", "(?s:.)", "[^\\n]",
    ];
    let mut re = String::from(rng.pick(&["", "", "", "", "^", r"\b", "(?m)^"]));
    for _ in 0..1 + rng.below(3) {
        re.push_str(rng.pick(&atoms));
        // A quantifier after a bare alternation applies to its last atom.
        re.push_str(rng.pick(&["", "", "", "", "*", "+", "?", "*?"]));
    }
    re.push_str(rng.pick(&["", "", "", "", "$", r"\n", r"\n?"]));
    re
}

/// A program that usually parses and mixes every command.
pub fn program(rng: &mut Rng) -> String {
    let mut text = String::new();
    // The shapes the optimizer recognizes deserve more than chance.
    if rng.below(8) == 0 {
        let lines = rng.pick(&[r"x/.*\n?/", r"x/.*\n/"]);
        let flags = rng.pick(&["", "g", "2"]);
        return format!("{lines} {{ s/{}/<$0>/{flags} }}", regex(rng));
    }
    if rng.below(2) == 0 {
        text.push_str(rng.pick(&[r"x/.*\n?/ ", r"x/.*\n/ ", r"x/.*\n?/s ", r"x/[^\n]*\n?/ "]));
    }
    pipeline(rng, 0, &mut text);
    text
}

fn pipeline(rng: &mut Rng, depth: usize, text: &mut String) {
    for i in 0..1 + rng.below(4) {
        if i > 0 {
            text.push(' ');
        }
        command(rng, depth, text);
    }
}

fn command(rng: &mut Rng, depth: usize, text: &mut String) {
    let replacement = ["", "z", "<$0>", "$1", r"\n", r"\U$0", r"\u$0\E!", "$$"];
    let flags = ["", "", "", "i", "s", "m"];
    match rng.below(if depth < 3 { 20 } else { 15 }) {
        0..=2 => {
            let op = rng.pick(&["x", "y", "z"]);
            *text += &format!("{op}/{}/{}", regex(rng), rng.pick(&flags));
        }
        3 | 4 => {
            let op = rng.pick(&["g", "v"]);
            *text += &format!("{op}/{}/{}", regex(rng), rng.pick(&flags));
        }
        5..=7 => {
            let flags = ["", "g", "g", "2", "2g", "i", "gi"];
            *text += &format!(
                "s/{}/{}/{}",
                regex(rng),
                rng.pick(&replacement),
                rng.pick(&flags)
            );
        }
        8 => *text += &format!("c/{}/", rng.pick(&["", "new", r"\n", r"\x41"])),
        9 => text.push('p'),
        10 => text.push('='),
        11 => text.push_str(rng.pick(&["+", "-", "N"])),
        12 => *text += &format!("~{}/{}/", rng.below(3), rng.pick(&["a", "ab", "aX1"])),
        13 => *text += &format!("r/{}/", rng.pick(&["", ",", r"\n"])),
        14 => *text += &format!("@{{ {} }}", awk(rng)),
        15 | 16 => {
            text.push_str("{ ");
            pipeline(rng, depth + 1, text);
            text.push_str(" }");
        }
        _ => {
            *text += &format!("/{}/ {{ ", regex(rng));
            pipeline(rng, depth + 1, text);
            text.push_str(" }");
        }
    }
}

fn awk(rng: &mut Rng) -> String {
    let mut text = String::new();
    if rng.below(4) == 0 {
        text += &format!("BEGIN {{ {} }}\n", statement(rng, 0));
    }
    if rng.below(3) == 0 {
        text += &format!("{} {{ {} }}\n", expression(rng, 0), statement(rng, 0));
    } else {
        text += &format!("{}\n", statement(rng, 0));
    }
    if rng.below(4) == 0 {
        text += &format!("END {{ {} }}", statement(rng, 0));
    }
    text
}

fn statement(rng: &mut Rng, depth: usize) -> String {
    let e = |rng: &mut Rng| expression(rng, 1);
    match rng.below(if depth < 2 { 14 } else { 7 }) {
        0 => format!("print {}, {}", e(rng), e(rng)),
        1 => format!("x = {}", e(rng)),
        2 => format!("${} = {}", rng.below(4), e(rng)),
        3 => format!("n[{}]++", e(rng)),
        4 => format!(
            "printf \"%s|%5.2f|%d\\n\", {}, {}, {}",
            e(rng),
            e(rng),
            e(rng)
        ),
        5 => format!("gsub(/{}/, \"<&>\")", rng.pick(&["a", "b*", "[0-9]+", "^"])),
        6 => String::from(rng.pick(&[
            "next",
            "exit 3",
            "NF = 2",
            "OFS = \"-\"",
            "FS = \",\"",
            "delete n",
        ])),
        7 | 8 => format!("if ({}) {{ {} }}", e(rng), statement(rng, depth + 1)),
        9 => format!(
            "for (i = 0; i < 3; i++) {{ {} }}",
            statement(rng, depth + 1)
        ),
        10 => format!("for (k in n) {{ {} }}", statement(rng, depth + 1)),
        11 => format!("while (w++ < 5) {{ {} }}", statement(rng, depth + 1)),
        _ => format!(
            "{}; {}",
            statement(rng, depth + 1),
            statement(rng, depth + 1)
        ),
    }
}

fn expression(rng: &mut Rng, depth: usize) -> String {
    let e = |rng: &mut Rng| expression(rng, depth + 1);
    match rng.below(if depth < 4 { 18 } else { 9 }) {
        0..=2 => format!("${}", rng.below(4)),
        3 | 4 => format!("{}", rng.below(12)),
        5 => String::from(rng.pick(&["\"a\"", "\"1\"", "\"\"", "\"é\"", "1e300", "-0.5"])),
        6 => String::from(rng.pick(&["NR", "NF", "x", "i", "n[1]", "RSTART"])),
        7 => String::from(rng.pick(&["/a/", "$1 ~ /b$/", "$0 !~ \"^a\"", "1 in n"])),
        8 => String::from(rng.pick(&["length", "x++", "--x", "substr($0, 2, 3)"])),
        9 | 10 => {
            let op = rng.pick(&["+", "-", "*", "/", "%", "^", "&&", "||"]);
            format!("({} {op} {})", e(rng), e(rng))
        }
        11 => {
            let op = rng.pick(&["<", "<=", "==", "!=", ">", ">="]);
            format!("({} {op} {})", e(rng), e(rng))
        }
        12 | 13 => format!("({} {})", e(rng), e(rng)),
        14 => format!("({} ? {} : {})", e(rng), e(rng), e(rng)),
        15 => format!("substr({}, {}, {})", e(rng), e(rng), e(rng)),
        16 => format!("sprintf(\"%c%x\", {}, {})", e(rng), e(rng)),
        _ => {
            let f = rng.pick(&["length", "int", "toupper", "tolower", "sqrt", "!", "-"]);
            format!("{f}({})", e(rng))
        }
    }
}
