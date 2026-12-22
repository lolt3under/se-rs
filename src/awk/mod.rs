//! The awk interpreter used by `@{ ... }`.
//!
//! Each incoming view is one record. A line-oriented caller selects lines
//! before the action:
//!
//! ```text
//! se 'x/.*\n?/ @{ sum += $1 END { print sum } }' nums.txt
//! ```
//!
//! This is the POSIX awk language minus the parts that do I/O of their own:
//! `getline`, output redirection, pipes, and `system`. The user-facing
//! description, including where it departs from POSIX, is `docs/awk.md`.

mod ast;
mod interp;
mod lexer;
mod parser;
mod printf;
mod regex;
mod text;
mod value;

pub use ast::Program;
pub use interp::Interp;

impl Program {
    /// Parse awk source up to the `}` closing the action; `src` starts just
    /// after the opening brace. Also returns the length consumed.
    pub fn parse_block(src: &str) -> anyhow::Result<(Program, usize)> {
        parser::parse_block(src)
    }
}

#[cfg(test)]
mod tests {
    /// Run `src` over one record per line, returning what it prints.
    fn run(src: &str, records: &[&str]) -> String {
        let program = format!(r"x/.*\n?/ @{{ {src} }}");
        let out = crate::run(&program, records.join("\n").as_bytes()).expect("run");
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn fields_and_nr_nf() {
        assert_eq!(run("{ print NR, NF, $1, $3 }", &["a b c"]), "1 3 a c\n");
    }

    #[test]
    fn arithmetic_and_sum_with_end() {
        assert_eq!(
            run("{ s += $1 } END { print s }", &["10", "20", "12"]),
            "42\n"
        );
    }

    #[test]
    fn begin_block_runs_first() {
        assert_eq!(
            run("BEGIN{ print \"start\" } { print $1 }", &["x"]),
            "start\nx\n"
        );
    }

    #[test]
    fn math_builtins() {
        assert_eq!(
            run("BEGIN{ print sqrt(16), int(3.9), log(1) }", &[]),
            "4 3 0\n"
        );
    }

    #[test]
    fn associative_array_and_for_in() {
        // Count word frequencies, then print the count for "a".
        let out = run(
            "{ c[$1]++ } END { print c[\"a\"], c[\"b\"] }",
            &["a", "b", "a", "a"],
        );
        assert_eq!(out, "3 1\n");
    }

    #[test]
    fn for_in_iterates_all_keys() {
        let out = run(
            "{ seen[$1]=1 } END { n=0; for (k in seen) n++; print n }",
            &["x", "y", "x"],
        );
        assert_eq!(out, "2\n");
    }

    #[test]
    fn string_builtins_and_concat() {
        assert_eq!(
            run("{ print toupper($1) \"=\" length($1) }", &["abc"]),
            "ABC=3\n"
        );
        assert_eq!(run("{ print substr($1, 2, 3) }", &["abcdef"]), "bcd\n");
    }

    #[test]
    fn printf_formats() {
        assert_eq!(
            run(
                "{ printf \"%5.2f|%-3s|%03d\\n\", $1, $2, $3 }",
                &["3.14159 hi 7"]
            ),
            " 3.14|hi |007\n"
        );
    }

    #[test]
    fn control_flow_if_ternary() {
        assert_eq!(
            run("{ print ($1 > 5 ? \"big\" : \"small\") }", &["8", "2"]),
            "big\nsmall\n"
        );
    }

    #[test]
    fn fs_split() {
        assert_eq!(run("BEGIN{FS=\":\"} { print $2 }", &["a:b:c"]), "b\n");
    }
}
