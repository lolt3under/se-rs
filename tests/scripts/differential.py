#!/usr/bin/env python3
"""Compare se with the installed grep, sed, and awk on random programs.

Usage: tests/scripts/differential.py path/to/se [--cases N] [--seed N] [--show N]

Exits 1 if anything differs. Not every difference is a bug in se: awks disagree
on index(s, ""), on comparing a field past NF, and on "%c" of zero, and some
collate strings by locale. See docs/compatibility.md.
"""

import argparse
import random
import subprocess

WORDS = ["foo", "bar", "a", "b", "10", "2", "-3", "0", "0.5", "1e3", "aXb", "abc",
         "007", "3x", "", "x:y", "a,b", "+5", ".5", "ab12"]
REGEXES = ["a", "^a", "[0-9]+", "b$", "a|b", "^$", r"[^a-z\n]", "x*", "(ab)+", "o{2}", "."]
FORMATS = ["%d", "%5d", "%s", "%-6s|", "%.2f", "%g", "%x", "%c", "%05d", "%e"]
LINES = r"x/.*\n?/"


class Generator:
    def __init__(self, seed):
        self.random = random.Random(seed)
        self.pick = self.random.choice
        self.int = self.random.randint

    def input(self):
        lines = [self.pick(["  ", " ", "\t", ","]).join(self.pick(WORDS) for _ in range(self.int(0, 5)))
                 for _ in range(self.int(0, 5))]
        return "".join(line + "\n" for line in lines).encode()

    def regex(self):
        return self.pick(REGEXES)

    def expression(self, depth=0):
        def e():
            return self.expression(depth + 1)

        leaves = [
            lambda: self.pick(["$1", "$2", "$3", "NF", "NR"]),
            lambda: str(self.pick([0, 1, 2, 7, 10, 1.5, 100])),
            lambda: '"%s"' % self.pick(["a", "b", "10", "2", "abc", ""]),
        ]
        nodes = [
            lambda: f"({e()} {self.pick(['+', '*'])} {e()})",
            lambda: f"({e()} {e()})",
            lambda: f"({e()} {self.pick(['<', '<=', '==', '!=', '>', '>='])} {e()})",
            lambda: f"length({e()})",
            lambda: f"substr({e()}, {self.int(1, 4)}, {self.int(-1, 5)})",
            lambda: f"index({e()}, {e()})",
            lambda: f"({e()} ? {e()} : {e()})",
            lambda: f"toupper({e()})",
            lambda: f"({e()} ~ /{self.regex()}/)",
            lambda: f'sprintf("{self.pick(FORMATS)}", {e()})',
        ]
        return self.pick(leaves if depth > 2 else leaves + nodes)()

    def statement(self):
        e = self.expression
        return self.pick([
            lambda: f"print {e()}, {e()}",
            lambda: f"x = {e()}; print x",
            lambda: f"$2 = {e()}; print; print NF",
            lambda: f'n = gsub(/{self.regex()}/, "{self.pick(["X", "<&>", ""])}"); print n, $0',
            lambda: f'n = sub(/{self.regex()}/, "-", $1); print n, $0, NF',
            lambda: f"NF = {self.int(0, 5)}; print",
            lambda: "c[$1]++; print c[$1]",
            lambda: f"n = split($0, p, /{self.regex()}/); print n, p[1], p[n]",
            lambda: f"print match($0, /{self.regex()}/), RSTART, RLENGTH",
            lambda: f'if ({e()}) print "y"; else print "n"',
        ])()

    def case(self):
        """An se program and the command line it should agree with."""
        kind = self.int(0, 2)
        if kind == 0:
            separator = self.pick(["", 'BEGIN { FS = "," } ', 'BEGIN { FS = "[ ,]+"; OFS = "-" } '])
            program = f"{separator}{{ {self.statement()} }}"
            return f"{LINES} @{{ {program} }}", ["awk", program]
        if kind == 1:
            steps = [f"s/{self.regex()}/{self.pick(['X', '<&>', ''])}/{self.pick(['', 'g', '2'])}"
                     for _ in range(self.int(1, 3))]
            return f"{LINES} {{ {' '.join(steps)} }}", ["sed", "-E", ";".join(steps)]
        regex = self.regex()
        if self.int(0, 1):
            return f"{LINES} v/{regex}/ p", ["grep", "-vE", regex]
        return f"{LINES} g/{regex}/ p", ["grep", "-E", regex]


def run(command, stdin):
    done = subprocess.run(command, input=stdin, capture_output=True, timeout=30)
    # grep uses status 1 for "no match".
    return done.stdout, done.returncode > (1 if command[0] == "grep" else 0)


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("se")
    parser.add_argument("--cases", type=int, default=2000)
    parser.add_argument("--seed", type=int, default=0)
    parser.add_argument("--show", type=int, default=20, help="differences to print")
    args = parser.parse_args()

    generate = Generator(args.seed)
    differences = 0
    for _ in range(args.cases):
        program, reference = generate.case()
        stdin = generate.input()
        ours, theirs = run([args.se, program], stdin), run(reference, stdin)
        if ours != theirs:
            differences += 1
            if differences <= args.show:
                print(f"{program}\n  input {stdin}\n  se    {ours}\n  {reference[0]:5} {theirs}")
    print(f"{differences} of {args.cases} cases differ")
    return differences > 0


if __name__ == "__main__":
    raise SystemExit(main())
