//! The awk sub-language, checked against what POSIX awk prints.

use se_rs::run;

/// Run an action over the lines of `input`.
#[track_caller]
fn awk(action: &str, input: &str) -> String {
    let program = format!("x/.*\\n?/ @{{ {action} }}");
    match run(&program, input.as_bytes()) {
        Ok(out) => String::from_utf8(out).unwrap(),
        Err(error) => panic!("{action}: {error}"),
    }
}

/// Value of an expression evaluated in `BEGIN`.
#[track_caller]
fn value(expression: &str) -> String {
    let out = awk(&format!("BEGIN {{ print {expression} }}"), "");
    out.strip_suffix('\n').unwrap().to_owned()
}

#[track_caller]
fn check(table: &[(&str, &str)]) {
    for (expression, expected) in table {
        assert_eq!(value(expression), *expected, "{expression}");
    }
}

#[test]
fn number_output() {
    check(&[
        ("0.1 + 0.2", "0.3"),
        ("1e6", "1000000"),
        ("999999.5", "1e+06"),
        ("0.00001234", "1.234e-05"),
        ("2 ^ 53 + 1", "9007199254740992"),
        ("1e20", "100000000000000000000"),
        ("-(2 ^ 63)", "-9223372036854775808"),
        ("2 ^ 64", "18446744073709551616"),
        ("-log(0)", "inf"),
        ("-0.0 + 0", "0"),
        ("1 / 3", "0.333333"),
        ("100000 * 100000", "10000000000"),
        ("0x10 + 0", "00"),
        ("\"0x10\" + 0", "0"),
        ("\"3x\" + 1", "4"),
        ("\".5.\" + 0", "0.5"),
        ("\"+7\" + 0", "7"),
        ("\"1e2x\" + 0", "100"),
        ("\"1e\" + 0", "1"),
    ]);
}

#[test]
fn precedence_and_associativity() {
    check(&[
        ("2 ^ 3 ^ 2", "512"),
        ("-2 ^ 2", "-4"),
        ("2 ^ -1", "0.5"),
        ("!0 + 1", "2"),
        ("1 - 1 - 1", "-1"),
        ("7 % 4 * 2", "6"),
        ("-7 % 3", "-1"),
        ("1 \" \" 2 + 3", "1 5"),
        ("1 \" \" -1", "1-1"),
        ("(1 < 2) (3 > 2)", "11"),
        ("1 ? 2 : 0 ? 3 : 4", "2"),
        ("0 || 1 && 0", "0"),
        ("(x = 3) + x++ + ++x", "11"),
        ("!x", "1"),
        ("1 == 1.0", "1"),
        ("\"a\" < \"b\"", "1"),
        ("10 < 9", "0"),
        ("\"10\" < \"9\"", "1"),
        ("\"abc\" ~ \"b\"", "1"),
        ("\"abc\" ~ /^b/", "0"),
    ]);
}

#[test]
fn uninitialized_values() {
    check(&[
        ("x + 0", "0"),
        ("length(x)", "0"),
        ("x == 0", "1"),
        ("x == \"\"", "1"),
        ("(1 in a) length(a)", "00"),
    ]);
    assert_eq!(awk("{ print $9 == 0, $9 == \"\", NF }", "a\n"), "1 1 1\n");
}

#[test]
fn input_that_looks_numeric_compares_numerically() {
    assert_eq!(
        awk("{ print ($1 < $2) }", "10 9\nabc 9\n1e1 10.5\n"),
        "0\n0\n1\n"
    );
    assert_eq!(
        awk("{ print ($1 == 1) }", "1.0\n+1\n01\n1x\n"),
        "1\n1\n1\n0\n"
    );
    // "0" as input is false; as a string constant it is true.
    assert_eq!(
        awk("{ print !$1, !\"0\" }", "0\n0.0\na\n"),
        "1 0\n1 0\n0 0\n"
    );
}

#[test]
fn string_functions() {
    check(&[
        ("substr(\"hello\", 2, 3)", "ell"),
        ("substr(\"hello\", 0, 2)", "h"),
        ("substr(\"hello\", -1, 3)", "h"),
        ("substr(\"hello\", 1.5, 1)", "e"),
        ("substr(\"hello\", 4)", "lo"),
        ("substr(\"hello\", 9)", ""),
        ("substr(\"hello\", 2, -1)", ""),
        ("substr(\"héllo\", 2, 2)", "él"),
        ("length(\"héllo\")", "5"),
        ("index(\"héllo\", \"l\")", "3"),
        ("index(\"abc\", \"z\")", "0"),
        ("toupper(\"aé\") tolower(\"AÉ\")", "AÉaé"),
        (
            "sprintf(\"%5.1f|%-4d|%04d|%x|%o|%c|%c\", 3.14159, 7, 42, 255, 8, 65, \"hi\")",
            "  3.1|7   |0042|ff|10|A|h",
        ),
        (
            "sprintf(\"%*d|%.*f|%%|%5s|%.2s\", 4, 7, 2, 1.005, \"ab\", \"abc\")",
            "   7|1.00|%|   ab|ab",
        ),
        (
            "sprintf(\"%e %G %i\", 12345.678, 0.00001, 3.9)",
            "1.234568e+04 1E-05 3",
        ),
        (
            "sprintf(\"%+d % d %#x %#o\", 5, 5, 255, 8)",
            "+5  5 0xff 010",
        ),
        ("match(\"foobar\", /o+/) RSTART RLENGTH", "222"),
        ("match(\"abc\", /z/) RSTART RLENGTH", "00-1"),
        ("int(-3.7) int(\"4x\")", "-34"),
    ]);
}

#[test]
fn sub_and_gsub() {
    let gsub = |call: &str| awk(&format!("{{ n = {call}; print n, $0 }}"), "banana\n");
    assert_eq!(gsub("gsub(/a/, \"<&>\")"), "3 b<a>n<a>n<a>\n");
    assert_eq!(gsub(r#"gsub(/a/, "\\&")"#), "3 b&n&n&\n");
    assert_eq!(gsub("sub(/an/, \"\")"), "1 bana\n");
    assert_eq!(gsub("gsub(/x*/, \"-\")"), "7 -b-a-n-a-n-a-\n");
    assert_eq!(gsub("gsub(\"n.\", \"N\")"), "2 baNN\n");
    assert_eq!(gsub("gsub(/z/, \"q\")"), "0 banana\n");
    assert_eq!(
        awk("{ sub(/b/, \"X\", $2); print; print NF }", "ab  bb\n"),
        "ab Xb\n2\n"
    );
}

#[test]
fn split_function() {
    let split = |args: &str| {
        awk(
            &format!(
                "{{ n = split({args}); s = n; for (i = 1; i <= n; i++) s = s \"|\" p[i]; print s }}"
            ),
            " a b,c \n",
        )
    };
    assert_eq!(split("$0, p"), "2|a|b,c\n");
    assert_eq!(split("$0, p, \",\""), "2| a b|c \n");
    assert_eq!(split("$0, p, /[ ,]/"), "5||a|b|c|\n");
    assert_eq!(split("\"\", p"), "0\n");
    assert_eq!(split("\"abc\", p, \"\""), "3|a|b|c\n");
    assert_eq!(split("\"a.b\", p, \".\""), "2|a|b\n");
}

#[test]
fn field_separators() {
    let count = |fs: &str, line: &str| {
        awk(
            &format!("BEGIN {{ FS = {fs} }} {{ print NF \":\" $2 }}"),
            line,
        )
    };
    assert_eq!(count("\",\"", "a,,b\n"), "3:\n");
    assert_eq!(count("\"|\"", "a|b\n"), "2:b\n");
    assert_eq!(count("\"\\t\"", "a b\tc\n"), "2:c\n");
    assert_eq!(count("\", *\"", "a,  b,c\n"), "3:b\n");
    assert_eq!(count("\" \"", "  a \t b  \n"), "2:b\n");
    // FS takes effect on the next record.
    assert_eq!(
        awk("{ FS = \":\"; print $1 }", "a:b c\na:b c\n"),
        "a:b\na\n"
    );
}

#[test]
fn assigning_fields_rebuilds_the_record() {
    assert_eq!(awk("{ $2 = \"X\"; print }", "a   b   c\n"), "a X c\n");
    assert_eq!(
        awk("{ $5 = \"e\"; print; print NF }", "a b\n"),
        "a b   e\n5\n"
    );
    assert_eq!(awk("{ NF = 2; print }", "a b c\n"), "a b\n");
    assert_eq!(
        awk("BEGIN { OFS = \"-\" } { $1 = $1 } 1", "a b c\n"),
        "a-b-c\n"
    );
    assert_eq!(awk("{ $0 = \"x y z\"; print $2, NF }", "a\n"), "y 3\n");
    assert_eq!(
        awk("{ $3 = \"\"; print; print NF }", "a b c d\n"),
        "a b  d\n4\n"
    );
}

#[test]
fn patterns_and_ranges() {
    let five = "1\n2\n3\n4\n5\n";
    assert_eq!(awk("NR == 2, NR == 4", five), "2\n3\n4\n");
    assert_eq!(awk("/2/, /2/", five), "2\n");
    assert_eq!(awk("/4/, /9/", five), "4\n5\n");
    assert_eq!(awk("$1 % 2\nEND { print NR }", five), "1\n3\n5\n5\n");
    assert_eq!(
        awk("NR == 1 { print \"one\"; next } { print }", "1\n2\n"),
        "one\n2\n"
    );
    assert_eq!(awk("!/2/ && $1 < 4", five), "1\n3\n");
}

#[test]
fn control_flow() {
    assert_eq!(
        awk(
            "BEGIN { for (;;) { if (++i > 3) break; if (i == 2) continue; print i } }",
            ""
        ),
        "1\n3\n"
    );
    assert_eq!(awk("BEGIN { do print i++; while (i < 2) }", ""), "0\n1\n");
    assert_eq!(
        awk(
            "BEGIN { if (0) print 1; else if (0) print 2; else print 3 }",
            ""
        ),
        "3\n"
    );
    assert_eq!(awk("BEGIN { while (i < 3) i++; print i }", ""), "3\n");
}

#[test]
fn newlines_comments_and_semicolons() {
    assert_eq!(
        awk(
            "BEGIN {\n  x = 1 # one\n  y = 2\n  print x +\\\n y\n}\n",
            ""
        ),
        "3\n"
    );
    assert_eq!(
        awk("BEGIN { if (1)\n print \"a\"\n else\n print \"b\" }", ""),
        "a\n"
    );
    assert_eq!(awk("BEGIN { x = 1 &&\n 1; print x; ; }", ""), "1\n");
    assert_eq!(
        awk("BEGIN { print \"}\" } # }\nEND { print \"/\" / 1 }", "")
            .lines()
            .count(),
        2
    );
}

#[test]
fn arrays() {
    assert_eq!(
        awk(
            "{ n[$1]++ } END { for (k in n) print k, n[k] }",
            "b\na\nb\n"
        ),
        "b 2\na 1\n"
    );
    assert_eq!(
        awk(
            "BEGIN { a[1, 2] = 3; for (k in a) { split(k, p, SUBSEP); print p[1], p[2] } print ((1, 2) in a) }",
            ""
        ),
        "1 2\n1\n"
    );
    assert_eq!(
        awk(
            "BEGIN { a[1]; a[2]; delete a[1]; print length(a); delete a; print length(a) }",
            ""
        ),
        "1\n0\n"
    );
    // A subscript with side effects is evaluated once.
    assert_eq!(awk("BEGIN { a[i++] += 5; print i, a[0] }", ""), "1 5\n");
    assert_eq!(
        awk(
            "BEGIN { a[0.1 + 0.2] = 1; print (\"0.3\" in a), (01 in a) }",
            ""
        ),
        "1 0\n"
    );
}

#[test]
fn functions() {
    assert_eq!(
        awk(
            "function fact(n) { return n < 2 ? 1 : n * fact(n - 1) } BEGIN { print fact(10) }",
            ""
        ),
        "3628800\n"
    );
    assert_eq!(
        awk(
            "function f(a, i) { i = 9; a[1] = i } BEGIN { i = 1; f(x); print x[1], i }",
            ""
        ),
        "9 1\n"
    );
    assert_eq!(
        awk(
            "function f(n,  local) { local[n] = 1; return length(local) } BEGIN { print f(1) f(2) }",
            ""
        ),
        "11\n"
    );
    assert_eq!(
        awk(
            "function f() { next } { f(); print \"no\" } END { print NR }",
            "a\nb\n"
        ),
        "2\n"
    );
    assert_eq!(
        awk(
            "function f() { exit } { x = 1 + f(); print \"no\" } END { print NR }",
            "a\nb\n"
        ),
        "1\n"
    );
    assert_eq!(
        awk("function f(x) { x = 5 } BEGIN { y = 1; f(y); print y }", ""),
        "1\n"
    );
}

#[test]
fn division_by_zero_is_an_error() {
    for action in ["1 / 0", "1 % 0", "x /= 0"] {
        let error = run(&format!("@{{ print ({action}) }}"), b"a").unwrap_err();
        assert!(error.to_string().contains("division by zero"), "{error}");
    }
}

#[test]
fn random_numbers_repeat_until_seeded() {
    let program = "BEGIN { print rand(), rand() }";
    assert_eq!(awk(program, ""), awk(program, ""));
    assert_eq!(
        awk(
            "BEGIN { srand(1); a = rand(); srand(1); print a == rand(), srand(5), srand() }",
            ""
        ),
        "1 1 5\n"
    );
    assert_eq!(
        awk(
            "BEGIN { for (i = 0; i < 1000; i++) { r = rand(); if (r < 0 || r >= 1) bad++ } print bad + 0 }",
            ""
        ),
        "0\n"
    );
}

#[test]
fn posix_regex_syntax() {
    check(&[
        ("\"a.b\" ~ /a\\.b/", "1"),
        ("\"a]b\" ~ /[]]/", "1"),
        ("\"a-b\" ~ /[a-]b/", "1"),
        ("\"x5\" ~ /[[:alpha:]][[:digit:]]/", "1"),
        ("\"aaa\" ~ /^a{3}$/", "1"),
        ("\"a/b\" ~ /a\\/b/", "1"),
        ("\"a\\\\b\" ~ /\\\\/", "1"),
        ("\"é\" ~ /^.$/", "1"),
    ]);
}

#[test]
fn records_keep_crlf_and_nul_out_of_the_way() {
    assert_eq!(awk("{ print $2 \".\" }", "a b\r\n"), "b.\n");
    assert_eq!(awk("{ print length($0) }", "a\0b\n"), "3\n");
}
