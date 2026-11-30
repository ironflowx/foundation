#!/usr/bin/env bash
# Usage: [BASE=origin/main] ci/survivors.sh --list [file...]
#        [BASE=origin/main] ci/survivors.sh [file...] -- <command...>
# Drops, one at a time, the conditions cargo-mutants never mutates (CODING_STANDARDS.md, "Test
# checks land red"; D129) and runs <command> on each mutant: a `.map_err(..)?` or a `?` becomes
# `.unwrap_or_default()`, so an error turns into a default value; in a string literal, an SQL
# `AND <conjunct>` or `ORDER BY <terms>` is dropped, and `MIN(a, b)` or `MAX(a, b)` becomes `(a)`,
# then `(b)`. With no file, it mutates the lines `git diff` adds to `crates/*/src/**/*.rs` since
# BASE's merge base with HEAD, uncommitted edits included, and runs from the repository's top;
# with files, every line of them. Lines of a `#[cfg(test)]` item, a file its parent declares
# `#[cfg(test)] mod <name>;`, and comments are skipped. `--list` prints the mutants and runs
# nothing.
# A mutant survives when <command> passes; it is unviable when it fails to compile (Cargo's
# `error[E` or `error: could not compile` in its output), and killed when it fails otherwise.
# Prints each survivor's row for the PR, then the counts. Exits 0 with no survivor, 1 with one, 2
# when it cannot check: bad usage, a bad BASE or file, a symbolic link, <command> failing with no
# mutant (0 mutants too), a file with a mutant that <command> or another hand changes or replaces
# (before the mutants, or by putting a mutant's file back itself), or a file it cannot restore,
# whose copy it then keeps and names. Each file is copied before its mutants are read from the
# copy. The file holding a mutant is restored from a copy after each mutant and at any exit, a
# HUP's, INT's or TERM's too, only while it still holds that mutant, so other edits survive; with
# a fresh mtime, so cargo rebuilds.
# shortcut: a lexer, not a parser, with these limits; upgrade if one hides a survivor a reviewer
# finds by hand:
# - a `?` counts only right after a name, `)`, `]`, `}` or `?` on its line; a `.map_err(` whose
#   arguments span lines is mutated as a plain `?`; a macro's `$(..)?` is skipped only when its
#   parentheses share the line.
# - SQL is any uppercase `AND`, `ORDER BY`, `MIN(` or `MAX(` in a string literal, outside its
#   `'..'` literals, prose too, and none in lowercase; `BETWEEN a AND b`'s `AND` is dropped as a
#   conjunct; WHERE's first or only conjunct, an `OR`, `ON` or `HAVING` condition, a `MIN` or `MAX`
#   of 3 or more arguments and `MIN (` with a space are not mutated, so are checked by hand; SQL
#   split across literals is mutated a literal at a time.
# - a test item is the one after `#[cfg(test)]`, not `cfg(all(test, ..))` or `#![cfg(test)]`, up
#   to its closing brace, or a `;`, `,`, `}` or closing `)` before any brace, so a test `static`
#   or `let` holding a closure `|a, b|` ends at its `,` and the rest is mutated; an out-of-line
#   test module is found by its declaration's code in the parent's file, so a `#[path]` one is
#   mutated.
# - unviable is read from the output, so a test that prints `error[E` is unviable, not killed.
# - the diff sees no untracked file nor a path git quotes even with core.quotePath off (a `"`,
#   `\` or control character in it); with --no-renames, a renamed file is mutated whole.
# - no mutant has a time limit: name one in <command>, `-- timeout 600 cargo test ..`.
set -uo pipefail
usage() {
  echo "usage: [BASE=origin/main] ci/survivors.sh --list [file...]"
  echo "       [BASE=origin/main] ci/survivors.sh [file...] -- <command...>"
  exit 2
}

# `perl -e "$program" diff` reads `git diff` and prints each file with the lines it adds,
# `<file>\t<n>,<n>...`; `list <file> <lines>` prints the row of each mutant of <lines> (`all`, or
# the comma-separated numbers); `apply <file> <lines> <k>` prints <file> with its k-th mutant.
IFS= read -r -d '' program <<'PERL'
use strict;
use warnings;
use Cwd qw(abs_path);

my $mode = shift @ARGV;
if ($mode eq "diff") {
  my ($file, %lines);
  while (<STDIN>) {
    # Each file's header starts afresh: a quoted path is skipped, never read as the last file's.
    undef $file if /^(?:diff --git |\+\+\+ )/;
    if (/^\+\+\+ b\/(.*)$/) {
      $file = $1;
    } elsif (defined $file && /^@@ -\S+ \+(\d+)(?:,(\d+))? @@/) {
      push @{$lines{$file}}, $1 .. $1 + ($2 // 1) - 1;
    }
  }
  for (sort keys %lines) {
    print "$_\t", join(",", @{$lines{$_}}), "\n" if @{$lines{$_}};
  }
  exit 0;
}

# $source is read; $file, the path it stands for, is shown and checked for a test module.
my ($source, $file, $filter, $pick) = @ARGV;
binmode STDOUT, ":encoding(UTF-8)";
my %want = map { $_ => 1 } split /,/, $filter;
my $unwrap = ".unwrap_or_default()";

# The lexer's state at a line's end: code, a string, a raw string of $hashes, or $nested comments.
my ($state, $hashes, $nested);

# A line as code alone, the same length: comments blanked, the insides of strings and characters
# made `_`; and where each string's text lies in it.
sub lex {
  my ($text) = @_;
  my ($mask, @strings, $from) = ("");
  $from = 0 if $state ne "code" && $state ne "comment";
  my $i = 0;
  while ($i < length $text) {
    my $c = substr($text, $i, 1);
    pos($text) = $i;
    if ($state eq "comment") {
      if ($text =~ /\G\*\//gc) {
        $state = "code" unless --$nested;
      } elsif ($text =~ /\G\/\*/gc) {
        $nested++;
      } else {
        pos($text) = $i + 1;
      }
      $mask .= " " x (pos($text) - $i);
    } elsif ($state eq "string" || $state eq "raw") {
      my $end = $state eq "string" ? qr/\G"/ : qr/\G"#{$hashes}/;
      if ($text =~ /$end/gc) {
        push @strings, [$from, $i];
        $state = "code";
        $mask .= substr($text, $i, pos($text) - $i);
      } else {
        pos($text) = $i + ($state eq "string" && $c eq "\\" ? 2 : 1);
        $mask .= "_" x (pos($text) - $i);
      }
    } elsif ($text =~ /\G\/\//gc) {
      pos($text) = length $text;
      $mask .= " " x (pos($text) - $i);
    } elsif ($text =~ /\G\/\*/gc) {
      ($state, $nested) = ("comment", 1);
      $mask .= "  ";
    } elsif ($text =~ /\G(?:(?<!\w)b?r(#*))?"/gc) {
      ($state, $hashes) = (defined $1 ? ("raw", length $1) : ("string", 0));
      $mask .= substr($text, $i, pos($text) - $i);
      $from = pos($text);
    } elsif ($text =~ /\G'(?:\\(?:x[0-9a-fA-F]{2}|u\{[0-9a-fA-F]+\}|.)|[^\\'])'/gc) {
      $mask .= "'" . "_" x (pos($text) - $i - 2) . "'";
    } else {
      pos($text) = $i + 1;
      $mask .= $c;
    }
    $i = pos($text);
  }
  push @strings, [$from, length $text] if $state eq "string" || $state eq "raw";
  return (substr($mask, 0, length $text), \@strings);
}

# The index of the bracket on the line that opens the one closing at $at, or undef.
sub opener {
  my ($mask, $at) = @_;
  my $depth = 0;
  for (my $i = $at; $i >= 0; $i--) {
    my $c = substr($mask, $i, 1);
    $depth++ if $c =~ /[)\]}]/;
    $depth-- if $c =~ /[(\[{]/;
    return $i if $depth == 0;
  }
  return undef;
}

# Where a dropped SQL clause from $from ends: before a $stop outside parentheses and `CASE .. END`,
# or a `)` closing one it is in, or at the literal's end; less trailing space and `\` continuations.
sub clause_end {
  my ($sql, $from, $stop) = @_;
  my ($depth, $cases, $end) = (0, 0, length $sql);
  pos($sql) = $from;
  while ($sql =~ /\G(?:\b(CASE|END)\b|($stop)|(\()|(\))|.)/gcs) {
    my $at = $-[0];
    if (defined $1 && $1 eq "CASE") {
      $cases++;
    } elsif (defined $1 && $cases > 0) {
      $cases--;
    } elsif ((defined $4 && $depth-- == 0) || ($depth == 0 && $cases == 0
      && (defined $2 || (defined $1 && $1 =~ /\A(?:$stop)\z/)))) {
      $end = $at;
      last;
    }
    $depth++ if defined $3;
  }
  while ($end > $from) {
    if (substr($sql, $end - 1, 1) =~ /\s/) {
      $end--;
    } elsif (substr($sql, $end) =~ /\A\r?\n/
      && substr($sql, 0, $end) =~ /(?<!\\)(?:\\\\)*\\\z/) {
      $end--;
    } else {
      last;
    }
  }
  return $end;
}

# Each mutant of a line's code: [operator, before, after, from, to, replacement].
sub mutate_code {
  my ($text, $mask) = @_;
  my (@out, %mapped);
  while ($mask =~ /\.map_err(\((?:[^()]++|(?1))*\))\?/g) {
    $mapped{$+[0] - 1} = 1;
    push @out, [".map_err(..)?", substr($text, $-[0], $+[0] - $-[0]), $unwrap, $-[0], $+[0],
      $unwrap];
  }
  while ($mask =~ /(?<=[\w)\]}?])\?/g) {
    my $at = $-[0];
    next if $mapped{$at};
    # A macro's `$(..)?` repeats; it does not propagate.
    my $open = substr($mask, $at - 1, 1) eq ")" ? opener($mask, $at - 1) : undef;
    next if defined $open && $open > 0 && substr($mask, $open - 1, 1) eq '$';
    # The expression it ends, for the row.
    my $from = $at;
    while ($from > 0) {
      my $c = substr($mask, $from - 1, 1);
      if ($c =~ /[\w.:!?<>]/) {
        $from--;
      } elsif ($c =~ /[)\]]/) {
        $from = opener($mask, $from - 1) // ($from - 1);
      } else {
        last;
      }
    }
    my $expr = substr($text, $from, $at - $from);
    push @out, ["?", "$expr?", "$expr$unwrap", $at, $at + 1, $unwrap];
  }
  return @out;
}

# Each mutant of a string literal's whole text, lines and all: [operator, where its keyword is,
# before, after, from, to, replacement].
sub mutate_sql {
  my ($sql) = @_;
  my @out;
  # SQL's own '..' literals, `''` inside one included, are text, not SQL.
  (my $plain = $sql) =~ s/'((?:[^']|'')*)('?)/"'" . "_" x length($1) . $2/ge;
  my $drop = sub {
    my ($op, $from, $keyword, $to) = @_;
    push @out, [$op, $keyword, substr($sql, $keyword, $to - $keyword), "", $from, $to, ""];
  };
  while ($plain =~ /[ \t]*\b(AND)\b/g) {
    $drop->("AND", $-[0], $-[1], clause_end($plain, $+[0], qr/\b(?:AND|OR|ORDER\s+BY|GROUP\s+BY
      |HAVING|LIMIT|OFFSET|RETURNING|UNION|INTERSECT|EXCEPT|WHERE|THEN|ELSE|END|ON\s+CONFLICT|SET
      |VALUES|FROM|(?:(?:(?:NATURAL\s+)?(?:(?:LEFT|RIGHT|FULL)(?:\s+OUTER)?|INNER)|CROSS|NATURAL)
      \s+)?JOIN|DO\s+(?:NOTHING|UPDATE))\b|;/x));
  }
  while ($plain =~ /[ \t]*\b(ORDER\s+BY)\b/g) {
    $drop->("ORDER BY", $-[0], $-[1], clause_end($plain, $+[0], qr/\b(?:LIMIT|OFFSET)\b|;/));
  }
  while ($plain =~ /\b(MIN|MAX)\(/g) {
    my ($op, $from, $open, $depth, $close, @commas) = ($1, $-[0], $+[0] - 1, 0);
    for my $i ($open .. length($plain) - 1) {
      my $c = substr($plain, $i, 1);
      $depth += $c eq "(" ? 1 : $c eq ")" ? -1 : 0;
      push @commas, $i if $c eq "," && $depth == 1;
      if ($depth == 0) {
        $close = $i;
        last;
      }
    }
    next unless defined $close && @commas == 1;
    my $call = substr($sql, $from, $close + 1 - $from);
    for ([$open + 1, $commas[0]], [$commas[0] + 1, $close]) {
      my $kept = substr($sql, $_->[0], $_->[1] - $_->[0]);
      # Less the space around it, a `\` continuation's too.
      $kept =~ s/^(?:\s|\\(?=\r?\n))+|(?:\s|\\(?=\r?\n))+$//g;
      push @out, [$op, $from, $call, "($kept)", $from, $close + 1, "($kept)"];
    }
  }
  return @out;
}

# Whether the module in $path is declared `#[cfg(test)] mod <name>;` by its parent, or by one of
# its parents', inside src: read as code, so a comment or string declaring it does not count.
sub test_only {
  my ($path) = @_;
  return 0 unless (abs_path($path) // $path) =~ m{\A((?:.*/)?src)/(.+)\.rs\z};
  my ($src, @parts) = ($1, split m{/}, $2);
  pop @parts if $parts[-1] eq "mod";
  while (@parts) {
    my $name = pop @parts;
    my $dir = join "/", $src, @parts;
    for my $parent (@parts ? ("$dir.rs", "$dir/mod.rs") : ("$src/lib.rs", "$src/main.rs")) {
      open(my $in, "<:encoding(UTF-8)", $parent) or next;
      ($state, $hashes, $nested) = ("code", 0, 0);
      my $code = join "\n", map { (lex($_))[0] } map { s/\r?\n\z//r } <$in>;
      return 1 if $code =~ /\#\s*\[\s*cfg\s*\(\s*test\s*\)\s*\](?:\s*\#\s*\[[^\]]*\])*\s*
        (?:pub(?:\s*\([^)]*\))?\s+)?mod\s+\Q$name\E\s*;/x;
    }
  }
  return 0;
}
exit 0 if $mode eq "list" && test_only($file);
open(my $in, "<:encoding(UTF-8)", $source) or die "survivors: cannot read $source: $!\n";
my @lines = <$in>;
close $in;
($state, $hashes, $nested) = ("code", 0, 0);

# Each line lexed, its line ending apart; and each string literal, its pieces on each line.
my (@text, @eol, @masks, @literals, $open);
for my $i (0 .. $#lines) {
  ($text[$i] = $lines[$i]) =~ s/(\r?\n)\z//;
  $eol[$i] = $1 // "";
  my ($mask, $strings) = lex($text[$i]);
  $masks[$i] = $mask;
  for my $k (0 .. $#$strings) {
    push @literals, $open = [] unless $k == 0 && $open;
    push @$open, [$i, @{$strings->[$k]}];
  }
  undef $open unless $state eq "string" || $state eq "raw";
}

# Which lines are a test item's, read across lines: an attribute may span them.
my (@test, @starts);
{
  my $all = join "\n", @masks;
  push @starts, 0;
  push @starts, $+[0] while $all =~ /\n/g;
  my ($line, $depth, $parens, $pending, $item, $at, $test_depth) = (0, 0, 0, 0, 0, 0);
  my $reach = sub {
    while ($line < $#starts && $starts[$line + 1] <= $_[0]) {
      $test[++$line] = $pending || defined $test_depth;
    }
  };
  $test[0] = 0;
  while ($all =~ /(\#\s*\[\s*cfg\s*\(\s*test\s*\)\s*\])
    |(?<!\.)\b(fn|impl|mod|struct|enum|trait|union)\b|([{}])|([(\[])|([)\]])|([;,])/gx) {
    $reach->($-[0]);
    if (defined $1) {
      $test[$line] = $pending = 1;
      ($item, $at) = (0, $parens);
      $reach->($+[0] - 1);
    } elsif (defined $2) {
      $item = 1;
    } elsif (defined $3 && $3 eq "{") {
      $depth++;
      # Nested in a test item, the outer one still ends it.
      $test_depth //= $depth if $pending;
      $pending = 0;
    } elsif (defined $3) {
      undef $test_depth if defined $test_depth && $depth == $test_depth;
      $depth--;
      $pending = 0;
    } elsif (defined $4) {
      $parens++;
    } elsif (defined $5) {
      # Closing the parentheses its attribute is in ends it: a parameter's or a tuple field's.
      $pending = 0 if --$parens < $at;
    } elsif ($parens == $at && ($6 eq ";" || !$item)) {
      # A field's or a match arm's `,`, or an item's `;`, ends it braceless; an item's own
      # parameters and where clause do not.
      $pending = 0;
    }
  }
  $reach->(length $all);
}

# Every mutant: [line, operator, before, after, from line, from column, to line, to column,
# replacement], in line order, code before strings.
my @mutants;
for my $i (0 .. $#lines) {
  push @mutants, map { [$i, @$_[0 .. 2], $i, $_->[3], $i, $_->[4], $_->[5]] }
    mutate_code($text[$i], $masks[$i]);
}
for my $literal (@literals) {
  my ($sql, @at) = ("");
  for (@$literal) {
    my ($i, $from, $to) = @$_;
    $sql .= $eol[$at[-1][0]] if @at;
    push @at, [$i, $from, length $sql];
    $sql .= substr($text[$i], $from, $to - $from);
  }
  # The line and column of an offset in $sql.
  my $place = sub {
    my ($off) = @_;
    my ($i, $from, $base) = @{(grep { $_->[2] <= $off } @at)[-1]};
    return ($i, $from + $off - $base);
  };
  for (mutate_sql($sql)) {
    my ($op, $keyword, $before, $after, $from, $to, $replacement) = @$_;
    push @mutants, [($place->($keyword))[0], $op, $before, $after, $place->($from), $place->($to),
      $replacement];
  }
}
my $count = 0;
utf8::decode(my $shown = $file);
for (@mutants[sort { $mutants[$a][0] <=> $mutants[$b][0] || $a <=> $b } 0 .. $#mutants]) {
  my ($i, $op, $before, $after, $from, $at, $to, $end, $replacement) = @$_;
  next if $test[$i] || !($filter eq "all" || grep { $want{$_ + 1} } $from .. $to);
  $count++;
  if ($mode eq "list") {
    my @cells = ($shown, $before, $after);
    for (@cells) {
      # One row a mutant: a string's line break, `\` continuation and all, is a space.
      s/[ \t]*\\?\r?\n[ \t]*/ /g;
      # A table cell ends at a bare `|`, in code too.
      s/\|/\\|/g;
    }
    print "| `$cells[0]:", $i + 1, "` | `$op` | `$cells[1] -> $cells[2]` |\n";
  } elsif ($count == $pick) {
    $lines[$from] = substr($text[$from], 0, $at) . $replacement . substr($text[$to], $end)
      . $eol[$to];
    $lines[$_] = "" for $from + 1 .. $to;
    print @lines;
    exit 0;
  }
}
die "survivors: $file has no mutant $pick\n" if $mode eq "apply";
PERL

list=0 files=() command=()
if [ "${1:-}" = --list ]; then
  list=1
  shift
  files=("$@")
else
  while [ $# -gt 0 ] && [ "$1" != -- ]; do
    files+=("$1")
    shift
  done
  [ $# -ge 2 ] || usage
  shift
  command=("$@")
fi

filters=()
if [ ${#files[@]} -eq 0 ]; then
  base=${BASE:-origin/main}
  git rev-parse -q --verify "$base^{commit}" >/dev/null || {
    echo "survivors: BASE '$base' names no commit"
    exit 2
  }
  top=$(git rev-parse --show-toplevel) && cd "$top" || exit 2
  merge=$(git merge-base "$base" HEAD) || {
    echo "survivors: BASE '$base' shares no commit with HEAD"
    exit 2
  }
  # Captured first, so a failing git cannot pass as no change; a path not quoted, so read; no
  # unchanged lines between hunks, whatever diff.interHunkContext says.
  diff=$(git -c core.quotePath=false diff --unified=0 --inter-hunk-context=0 --no-renames \
    --no-color --no-ext-diff --src-prefix=a/ --dst-prefix=b/ "$merge" -- \
    ':(glob)crates/*/src/**/*.rs') || exit 2
  changed=$(perl -e "$program" diff <<<"$diff") || exit 2
  while IFS=$'\t' read -r file lines; do
    [ -n "$file" ] || continue
    files+=("$file")
    filters+=("$lines")
  done <<<"$changed"
else
  for file in "${files[@]}"; do
    filters+=(all)
  done
fi
# A link is refused: a mutant copied onto it would land in the file it names.
for file in ${files[@]+"${files[@]}"}; do
  [ ! -L "$file" ] || {
    echo "survivors: $file is a symbolic link"
    exit 2
  }
  [ -f "$file" ] && [ -r "$file" ] || {
    echo "survivors: $file is not a readable file"
    exit 2
  }
done

# Whether $1 is still a plain file holding the bytes of $2.
same() { [ -f "$1" ] && [ ! -L "$1" ] && cmp -s -- "$1" "$2"; }
changed() {
  echo "survivors: $1 changed during the run, so it cannot check"
  exit 2
}
if [ "$list" -eq 0 ]; then
  # A template, since macOS ignores TMPDIR without one.
  dir=$(mktemp -d "${TMPDIR:-/tmp}/survivors.XXXXXX") || exit 2
  # The one file holding a mutant, its copy and the mutant; and whether a copy is kept.
  active_file='' active_backup='' active_mutant=$dir/mutant kept=''
  # Puts back the file holding a mutant, only while it holds that mutant: a directory, a link or
  # another hand's edit there is not this run's to overwrite. Without -p: a fresh mtime, so cargo
  # rebuilds instead of keeping a mutant's build.
  restore() {
    [ -n "$active_file" ] || return 0
    if same "$active_file" "$active_backup" ||
      { same "$active_file" "$active_mutant" && cp -- "$active_backup" "$active_file" &&
        same "$active_file" "$active_backup"; }; then
      active_file=''
      return 0
    fi
    echo "survivors: cannot restore $active_file; its copy is $active_backup"
    active_file='' kept=1
    return 1
  }
  finish() {
    trap '' HUP INT TERM
    restore
    [ -z "$kept" ] || exit 2
    rm -rf -- "$dir"
  }
  trap finish EXIT
  trap 'exit 2' HUP INT TERM
  # Copied before the mutants are read, so each mutant is of the copy the run restores.
  for ((i = 0; i < ${#files[@]}; i++)); do
    cp -p -- "${files[$i]}" "$dir/$i" || exit 2
  done
fi

# Each mutant's row, its file's index and its number in that file; and the files holding one.
rows=() owners=() picks=() used=()
for ((i = 0; i < ${#files[@]}; i++)); do
  source=${files[$i]}
  [ "$list" -eq 1 ] || source=$dir/$i
  listed=$(perl -e "$program" list "$source" "${files[$i]}" "${filters[$i]}") || exit 2
  n=0
  while IFS= read -r row; do
    [ -n "$row" ] || continue
    n=$((n + 1))
    rows+=("$row")
    owners+=("$i")
    picks+=("$n")
    used[i]=1
  done <<<"$listed"
done
total=${#rows[@]}
if [ "$list" -eq 1 ]; then
  [ "$total" -eq 0 ] || printf '%s\n' "${rows[@]}"
  exit 0
fi

# Run with 0 mutants too: a failing command cannot pass as nothing to check.
if ! output=$("${command[@]}" 2>&1); then
  echo "$output"
  echo "survivors: '${command[*]}' fails with no mutant, so it cannot check"
  exit 2
fi
if [ "$total" -eq 0 ]; then
  echo "survivors: 0 survived, 0 killed, 0 unviable (0 mutants)"
  exit 0
fi
# A file the command edits, unless it holds no mutant, would make each mutant a different file's.
for ((i = 0; i < ${#files[@]}; i++)); do
  [ -z "${used[i]:-}" ] || same "${files[$i]}" "$dir/$i" || changed "${files[$i]}"
done

survived=0 killed=0 unviable=0
for ((k = 0; k < total; k++)); do
  i=${owners[$k]}
  file=${files[$i]}
  same "$file" "$dir/$i" || changed "$file"
  perl -e "$program" apply "$dir/$i" "$file" "${filters[$i]}" "${picks[$k]}" >"$active_mutant" || {
    echo "survivors: cannot write mutant ${picks[$k]} of $file"
    exit 2
  }
  active_file=$file active_backup=$dir/$i
  cp -- "$active_mutant" "$file" || exit 2
  output=$("${command[@]}" 2>&1)
  code=$?
  # A command that puts the file back itself tested no mutant; any other change, restore refuses.
  if ! same "$file" "$active_mutant" && same "$file" "$active_backup"; then
    active_file=''
    changed "$file"
  fi
  restore || exit 2
  if [ "$code" -eq 0 ]; then
    survived=$((survived + 1))
    echo "${rows[$k]} survives |"
  elif grep -qE 'error\[E|error: could not compile' <<<"$output"; then
    unviable=$((unviable + 1))
  else
    killed=$((killed + 1))
  fi
done
echo "survivors: $survived survived, $killed killed, $unviable unviable ($total mutants)"
[ "$survived" -eq 0 ] || exit 1
