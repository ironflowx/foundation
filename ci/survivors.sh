#!/usr/bin/env bash
# Usage: [BASE=origin/main] ci/survivors.sh --list [file...]
#        [BASE=origin/main] ci/survivors.sh [file...] -- <command...>
# Drops, one at a time, the conditions cargo-mutants never mutates (CODING_STANDARDS.md, "Test
# checks land red"; D129) and runs <command> on each mutant: a `.map_err(..)?` or a `?` becomes
# `.unwrap_or_default()`, so an error turns into a default value; in a string literal, an SQL
# `AND <conjunct>` or `ORDER BY <terms>` is dropped, and `MIN(a, b)` or `MAX(a, b)` becomes `(a)`,
# then `(b)`. With no file, it mutates the lines `git diff` adds to `crates/*/src/**/*.rs` since
# BASE's merge base with HEAD, uncommitted edits included, and runs from the repository's top;
# with files, every line of them. Lines of a `#[cfg(test)]` item, and comments, are skipped.
# `--list` prints the mutants and runs nothing.
# A mutant survives when <command> passes; it is unviable when it fails to compile (`error[E` or
# `error: could not compile` in its output), and killed when it fails otherwise. Prints each
# survivor's row for the PR, then the counts. Exits 0 with no survivor, 1 with one, 2 when it
# cannot check: bad usage, a bad BASE or file, <command> failing with no mutant, or a file it
# cannot restore, whose copy it then keeps and names. A file is restored from a copy after each
# mutant and at any exit, an interrupt's too, so uncommitted edits survive, with a fresh mtime,
# so cargo rebuilds.
# shortcut: a lexer of one line at a time, not a parser, with these limits; upgrade if one hides a
# survivor a reviewer finds by hand:
# - a `?` counts only right after a name, `)`, `]`, `}` or `?` on its line; a `.map_err(` whose
#   arguments span lines is mutated as a plain `?`; a macro's `$(..)?` is skipped only when its
#   parentheses share the line.
# - SQL is any uppercase `AND`, `ORDER BY`, `MIN(` or `MAX(` in a string literal, prose too, and
#   none in lowercase; `BETWEEN a AND b`'s `AND` is dropped as a conjunct; a conjunct or an
#   `ORDER BY` that runs onto the literal's next line is dropped to its line's end, and SQL split
#   across literals is mutated a literal at a time.
# - a test item is the one after `#[cfg(test)]` exactly, not `cfg(all(test, ..))` or
#   `#![cfg(test)]`, up to its closing brace, or a `;` before any brace.
# - unviable is read from the output, so a test that prints `error[E` is unviable, not killed.
# - the diff sees neither untracked files nor a path git quotes.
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

my $mode = shift @ARGV;
if ($mode eq "diff") {
  my ($file, %lines);
  while (<STDIN>) {
    if (/^\+\+\+ (?:b\/(.*)|\/dev\/null)$/) {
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

my ($file, $filter, $pick) = @ARGV;
open(my $in, "<:encoding(UTF-8)", $file) or die "survivors: cannot read $file: $!\n";
my @lines = <$in>;
close $in;
binmode STDOUT, ":encoding(UTF-8)";
my %want = map { $_ => 1 } split /,/, $filter;
my $unwrap = ".unwrap_or_default()";

# The lexer's state at a line's end: code, a string, a raw string of $hashes, or $nested comments.
my ($state, $hashes, $nested) = ("code", 0, 0);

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

# Where a dropped SQL clause from $from ends: before a top-level $stop or `)`, or at the literal's
# end on the line, less trailing space.
sub clause_end {
  my ($sql, $from, $stop) = @_;
  my ($depth, $end) = (0, length $sql);
  pos($sql) = $from;
  while ($sql =~ /\G(?:($stop)|(\()|(\))|.)/gcs) {
    if ((defined $1 && $depth == 0) || (defined $3 && $depth-- == 0)) {
      $end = $-[0];
      last;
    }
    $depth++ if defined $2;
  }
  $end-- while $end > $from && substr($sql, $end - 1, 1) =~ /\s/;
  return $end;
}

# Each mutant of a line: [operator, before, after, the mutated line].
sub mutate {
  my ($text, $mask, $strings) = @_;
  my (@out, %mapped);
  my $edit = sub { substr($text, 0, $_[0]) . $_[2] . substr($text, $_[1]) };
  while ($mask =~ /\.map_err(\((?:[^()]++|(?1))*\))\?/g) {
    $mapped{$+[0] - 1} = 1;
    push @out, [".map_err(..)?", substr($text, $-[0], $+[0] - $-[0]), $unwrap,
      $edit->($-[0], $+[0], $unwrap)];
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
    push @out, ["?", "$expr?", "$expr$unwrap", $edit->($at, $at + 1, $unwrap)];
  }
  for (@$strings) {
    my ($start, $end) = @$_;
    my $sql = substr($text, $start, $end - $start);
    my $drop = sub {
      my ($op, $from, $keyword, $to) = @_;
      push @out, [$op, substr($sql, $keyword, $to - $keyword), "",
        $edit->($start + $from, $start + $to, "")];
    };
    while ($sql =~ /\s*\b(AND)\b/g) {
      $drop->("AND", $-[0], $-[1], clause_end($sql, $+[0],
        qr/\b(?:AND|OR|ORDER\s+BY|GROUP\s+BY|HAVING|LIMIT|OFFSET)\b|;/));
    }
    while ($sql =~ /\s*\b(ORDER\s+BY)\b/g) {
      $drop->("ORDER BY", $-[0], $-[1], clause_end($sql, $+[0], qr/\b(?:LIMIT|OFFSET)\b|;/));
    }
    while ($sql =~ /\b(MIN|MAX)\(/g) {
      my ($op, $from, $open, $depth, $close, @commas) = ($1, $-[0], $+[0] - 1, 0);
      for my $i ($open .. length($sql) - 1) {
        my $c = substr($sql, $i, 1);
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
        (my $kept = substr($sql, $_->[0], $_->[1] - $_->[0])) =~ s/^\s+|\s+$//g;
        push @out, [$op, $call, "($kept)", $edit->($start + $from, $start + $close + 1, "($kept)")];
      }
    }
  }
  return @out;
}

my ($depth, $pending, $test_depth, $count) = (0, 0, undef, 0);
for my $i (0 .. $#lines) {
  my $text = $lines[$i];
  my $eol = $text =~ s/(\r?\n)\z// ? $1 : "";
  my ($mask, $strings) = lex($text);
  my $test = $pending || defined $test_depth;
  while ($mask =~ /(#\s*\[\s*cfg\s*\(\s*test\s*\)\s*\])|([{};])/g) {
    if (defined $1) {
      $pending = $test = 1;
    } elsif ($2 eq "{") {
      $depth++;
      ($test_depth, $pending) = ($depth, 0) if $pending;
    } elsif ($2 eq "}") {
      undef $test_depth if defined $test_depth && $depth == $test_depth;
      $depth--;
    } elsif (!defined $test_depth) {
      $pending = 0;
    }
  }
  next if $test || !($filter eq "all" || $want{$i + 1});
  for (mutate($text, $mask, $strings)) {
    my ($op, $before, $after, $mutated) = @$_;
    $count++;
    if ($mode eq "list") {
      # A table cell ends at a bare `|`, in code too.
      s/\|/\\|/g for $before, $after;
      print "| `$file:", $i + 1, "` | `$op` | `$before -> $after` |\n";
    } elsif ($count == $pick) {
      $lines[$i] = $mutated . $eol;
      print @lines;
      exit 0;
    }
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
  # Captured first, so a failing git cannot pass as no change.
  diff=$(git diff --unified=0 --no-renames --no-color --no-ext-diff --src-prefix=a/ \
    --dst-prefix=b/ "$merge" -- ':(glob)crates/*/src/**/*.rs') || exit 2
  changed=$(perl -e "$program" diff <<<"$diff") || exit 2
  while IFS=$'\t' read -r file lines; do
    [ -n "$file" ] || continue
    files+=("$file")
    filters+=("$lines")
  done <<<"$changed"
else
  for file in "${files[@]}"; do
    [ -f "$file" ] && [ -r "$file" ] || {
      echo "survivors: $file is not a readable file"
      exit 2
    }
    filters+=(all)
  done
fi

# Each mutant's row, its file's index and its number in that file.
rows=() owners=() picks=()
for ((i = 0; i < ${#files[@]}; i++)); do
  listed=$(perl -e "$program" list "${files[$i]}" "${filters[$i]}") || exit 2
  n=0
  while IFS= read -r row; do
    [ -n "$row" ] || continue
    n=$((n + 1))
    rows+=("$row")
    owners+=("$i")
    picks+=("$n")
  done <<<"$listed"
done
total=${#rows[@]}
if [ "$list" -eq 1 ]; then
  [ "$total" -eq 0 ] || printf '%s\n' "${rows[@]}"
  exit 0
fi
if [ "$total" -eq 0 ]; then
  echo "survivors: 0 survived, 0 killed, 0 unviable (0 mutants)"
  exit 0
fi

if ! output=$("${command[@]}" 2>&1); then
  echo "$output"
  echo "survivors: '${command[*]}' fails with no mutant, so it cannot check"
  exit 2
fi
# A template, since macOS ignores TMPDIR without one.
dir=$(mktemp -d "${TMPDIR:-/tmp}/survivors.XXXXXX") || exit 2
for ((i = 0; i < ${#files[@]}; i++)); do
  cp -p "${files[$i]}" "$dir/$i" || {
    rm -rf "$dir"
    exit 2
  }
done
# Restored without -p: a fresh mtime, so cargo rebuilds instead of keeping a mutant's build.
restore() {
  trap '' INT TERM
  local i kept=0
  for ((i = 0; i < ${#files[@]}; i++)); do
    cp "$dir/$i" "${files[$i]}" || {
      echo "survivors: cannot restore ${files[$i]}; its copy is $dir/$i"
      kept=1
    }
  done
  [ "$kept" -eq 0 ] || exit 2
  rm -rf "$dir"
}
trap restore EXIT
trap 'exit 2' INT TERM

survived=0 killed=0 unviable=0
for ((k = 0; k < total; k++)); do
  i=${owners[$k]}
  file=${files[$i]}
  perl -e "$program" apply "$dir/$i" "${filters[$i]}" "${picks[$k]}" >"$file" || {
    echo "survivors: cannot write mutant ${picks[$k]} of $file"
    exit 2
  }
  output=$("${command[@]}" 2>&1)
  code=$?
  cp "$dir/$i" "$file" || exit 2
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
