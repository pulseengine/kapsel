# Workflow scanner, Phase 0 report

Phase 0 of the dogfooding rollout (REQ-KS-015, FEAT-KS-011, DD-KS-014): run
`kapsel check` over every `run:` block of a repository's workflows, offline, and
measure the gap before any gate uses the result. The scanner is advisory: it exits 0
unless the parser crashed.

```
kapsel-scan --rule run-blocks [--root DIR]... [--repos-in DIR] [--json] [--verbose]
```

- `--root` may repeat; `--repos-in DIR` scans each subdirectory of `DIR` as a repository.
  With more than one repository a `TOTAL` section follows.
- A block is `plan` (checked, possibly with warnings), `refused` (with rule ids and
  constructs), `not-shell` (an effective `shell:` that is not `bash`, `sh` or `kapsel`,
  with or without a `{0}` template, so `pwsh`, `python`, `cmd` are skipped), or `crash`
  (a panic caught with `catch_unwind`; it must never happen and is the only exit-1 case).
- The effective shell is the step's `shell:`, else the job's `defaults.run.shell`, else the
  workflow's, else `pwsh` for a job whose literal `runs-on` names a Windows label, else bash.
- Each `${{ ... }}` is replaced by a word of the same byte length (`xxxx`), so a
  finding's offset in the checked text is its offset in the YAML value. The scalar's lines
  are matched back to the YAML lines (literal `|`, folded `>`, plain and quoted), so a
  finding prints `file:line:column` of the original YAML. For a folded `>` line, which
  joins several YAML lines, the finding points at the first of those lines. An expression that spans lines
  becomes a backslash-newline continuation so it stays one word.
- Block counts are of steps with `run:`. A `run:` key that is not a step (`outputs.run`,
  `with.run`, `defaults.run`) is not a block. A file whose `run:` keys cannot be paired
  with its parsed steps is listed under `errors` and counted in no class.

## Fleet result (kapsel at 533534a plus this change)

Snapshots of the main-branch workflows of 26 pulseengine repositories (the snapshot
directory also holds an empty `.github` directory and two text files, which are not
counted) and, separately, kapsel's own workflows.

| Set | run: blocks | plan | refused | not-shell | crash |
|---|---:|---:|---:|---:|---:|
| fleet (26 repositories) | 2913 | 53 | 2855 | 5 | **0** |
| kapsel's own workflows | 64 | 3 | 61 | 0 | **0** |
| total | 2977 | 56 | 2916 | 5 | **0** |

The stretch target (docs/plan.md, v0.3.0) is met: every `run:` block is classified and the
crash count is 0. Every explicit `shell:` in the snapshots is `bash`; the 5 not-shell
blocks are shell-less steps of jobs on a literal Windows `runs-on`, which GitHub runs with
pwsh. A `runs-on` that is an expression (`${{ matrix.os }}`) is undecided and keeps the bash
default, so on a mixed matrix a Windows step can still be counted as shell.

### Top refused constructs (fleet; parse refusals, KS-R000)

| Construct | Count |
|---|---:|
| `if` | 886 |
| `syntax` (follow-on errors after an unsupported construct, mostly `case`, `(` and `)`) | 612 |
| `param-operator` (`${x:-d}`, `${x%%..}`) | 519 |
| `brace-group` | 401 |
| `arithmetic` | 162 |
| `case` | 94 |
| `subshell` | 58 |
| `here-string` | 57 |
| `function-definition` | 46 |
| `process-substitution` | 37 |
| `array-assignment` | 32 |
| `compound-redirect` | 25 |
| `double-bracket` | 18 |
| `tilde` | 12 |
| `background` | 11 |

### Refusal rules (fleet; findings, a block can hold several)

| Rule | Meaning | Count |
|---|---|---:|
| KS-R000 | construct outside the shell subset | 2976 |
| KS-R009 | not a built-in command (`cargo`, `python3`, `python`, `pip`, `sudo` lead) | 2931 |
| KS-R005 | `set` is not a built-in (`set -euo pipefail`) | 429 |
| KS-R010 | dynamic command name | 91 |
| KS-R001 | `\|\| true` or `\|\| :` | 64 |
| KS-R004 | code from strings (`eval`, `bash -c`, `source`) | 23 |
| KS-R007 | background job or `nohup` | 11 |
| KS-R003 | recursive `rm` on a path that can be root, home or cwd | 5 |
| KS-R008 | kill by pattern | 2 |
| KS-R006 | network fetch into an interpreter | 1 |

### Warnings in blocks that planned or refused (fleet)

| Rule | Meaning | Count |
|---|---|---:|
| KS-R017 | path starts with a variable that may be empty | 384 |
| KS-R014 | `cd X; cmd` | 97 |
| KS-R011 | `cmd \|\| echo ...` as the last step | 22 |
| KS-R012 | unquoted expansion in a redirect target | 16 |
| KS-R002 | `2>/dev/null` hiding a failure | 7 |
| KS-R016 | pipeline status hides an earlier stage | 3 |

### Reading the numbers

Almost all of the 2855 refusals are the v0.3.0 subset boundary: `cargo`, `python3` and
other native tools wait for v0.5 (REQ-KS-030), and `if`, `case`, parameter operators and
brace groups are outside the first shell. The rules the plan names as the point of the
scanner are KS-R001 (64 findings), KS-R003 (5) and KS-R011 (22 warnings). Rerun after each
parser addition to watch the plan count rise.

## Fleet result after the v0.4 subset (REQ-KS-027)

The same snapshot of 26 repositories, scanned on 2026-12-04 by `kapsel-scan` built at
058e1b3 (main before v0.4) and at 15d625f (main with `if`, `{ }`, `case`, the POSIX
parameter operators and `$(( ))`). The 058e1b3 build plans 56 fleet blocks where the table
above, from 533534a, has 53.

| Build | run: blocks | plan | refused | not-shell | crash |
|---|---:|---:|---:|---:|---:|
| 058e1b3 | 2913 | 56 | 2852 | 5 | **0** |
| 15d625f | 2913 | **89** | 2819 | 5 | **0** |

- `if`, `brace-group`, `arithmetic` and `case` no longer appear among the refused
  constructs.
- `param-operator` still appears 110 times. These are bash forms outside POSIX, not one of
  the 13 POSIX operators. A sample of 43 distinct sites found three kinds: array subscripts
  (`${a[@]}`, `${a[0]}`, `${a[*]}`, 27 sites), substrings (`${x:0:7}`, 10) and pattern
  replacement (`${x//a/b}`, 6).
- Most refusals are now rules, not syntax. KS-R009 (a native tool such as `cargo`)
  accounts for 4129 findings. It counts more than before, because the checker now reaches
  commands inside `if` and `{ }` bodies. KS-R005 (`set -euo pipefail`) accounts for 706.
- KS-R000 fell from 2976 to 755 findings. Its leading constructs are `syntax` (185),
  `param-operator` (110), `compound-redirect` (98) and `param-word` (74).

Reproduce with `kapsel-scan --rule run-blocks --repos-in <dir of repository checkouts> --json`.
The snapshots are not committed.

## The fork-guard rule

`kapsel-scan --rule fork-guard` (the default rule) checks every job whose `runs-on` can
select a self-hosted runner. Only the `runs-on` value is evaluated: a fork pull request
must resolve it to a hosted label. A job-level `if:` that skips fork pull requests does
not count as the guard, and such a job is reported `FAIL`; move the condition into
`runs-on`, as the `help:` line after the summary shows. A repository with no
self-hosted job exits 1 with "this check compared nothing".

The guard may also sit in a matrix entry that `runs-on` reads (kapsel#151), as in
pulseengine/zwinger's `ci.yml`:

```yaml
strategy:
  matrix:
    include:
      - name: self-hosted x64
        runs-on: ${{ (github.event_name != 'pull_request' || github.event.pull_request.head.repo.full_name == github.repository) && '["self-hosted","linux","x64","rust-cpu"]' || '"ubuntu-24.04"' }}
      - name: hosted aarch64
        runs-on: '"ubuntu-24.04-arm"'
runs-on: ${{ fromJSON(matrix.runs-on) }}
```

Every value the key can take, in the matrix list and in every `include` entry, is
enumerated. A value that is one whole `${{ }}` expression is evaluated for a fork pull
request (the `matrix` context is not available there), and `runs-on` is then evaluated
once per resulting value; it passes only when every one resolves to a hosted label. A
`runs-on` key inside `strategy.matrix` is judged through the job's `runs-on` only when
that job-level `runs-on` reads `matrix.runs-on`. Otherwise it is a site of its own and is
judged as written. That covers a reusable-workflow (`uses:`) job, which has no `runs-on`,
and a job whose `runs-on` reads other keys. These stay `FAIL`, with the `help:` line,
because they cannot be evaluated completely or can pick a self-hosted runner for a fork:

- an entry with no guard, or a condition that is not the fork guard (for example
  `github.repository_owner == ...`);
- an entry whose fork branch is a job output or any other value not known before the
  run (`needs.*.outputs.*`, `inputs.*`, `vars.*`), passed to `fromJSON` or not;
- an entry with text around a `${{ }}` expression, or a list holding one;
- an `include` entry that adds an unguarded self-hosted runner;
- a matrix, matrix key or `include:` that is itself an expression (`${{ fromJSON(...) }}`),
  even of a literal: it is not enumerated.

Labels and context names are matched without regard to case (`Self-Hosted`,
`Matrix.os`). Numbers are numbers: `0`, `-0` and NaN are falsy, so `!matrix.n` with
`n: 0` is true. A comparison between a number and a string is not modelled, so it may be
true or false.

Known gaps, tracked as issues:
- a `runs-on` that mentions neither `self-hosted` nor `matrix` is not a site (#179);
- any `ubuntu-`, `macos-` or `windows-` prefix counts as a hosted label (#180);
- `github.event_name` is fixed to `pull_request`, so other events a fork can trigger are
  not evaluated (#181).

Install and run (needs rustc 1.100 or later; earlier compilers refuse the workspace's
`rust-version`):

```
cargo install --locked --git https://github.com/pulseengine/kapsel --tag v0.3.0 kapsel-scan
kapsel-scan --root . --rule fork-guard
```

## The pull-request-target rule

`kapsel-scan --rule pull-request-target` (REQ-KS-066, opt-in) fails on every workflow
whose `on:` includes `pull_request_target`, unless the repository allows that file. A
`pull_request` run from a fork gets no secrets and waits for approval; a
`pull_request_target` run gets neither restriction, so each one must be a written
decision. The trigger is read from the parsed YAML in all three forms (`on:
pull_request_target`, a list item, a map key); a comment or any other string that mentions
it does not count.

The allow file is `.github/kapsel-scan.toml`:

```toml
[[pull-request-target.allow]]
workflow = "dependabot-auto-merge.yml"   # or ".github/workflows/dependabot-auto-merge.yml"
justification = "enables auto-merge for Dependabot bumps; runs only for dependabot[bot]"
```

The justification must be one non-empty line; unknown keys, a duplicate entry and a
path outside `.github/workflows` fail. An entry that matches no workflow triggering on
`pull_request_target` fails, so stale entries do not pile up.

An allowed workflow passes only if every job the trigger can reach meets all four guard
properties. A job whose `if:` requires another `github.event_name` (or is `false`) is not
reachable and is not checked.

1. The job-level `if:` restricts the actor: one `&&` term is `github.actor == '<name>'`
   (or `github.triggering_actor`), or every `||` branch is.
2. An `actions/checkout` step's `ref:` and `repository:` are literals or name the base
   (`github.sha`, `github.base_ref`, `github.event.pull_request.base.*`, ...). The PR head
   (`github.event.pull_request.head.*`, `github.head_ref`) fails, and so does any other
   expression (fail closed). Input names are compared case-insensitively (`REF:` reaches
   checkout as `ref`, because the runner exports inputs as `INPUT_<NAME>` in upper case).
   In a job that runs checkout, an `INPUT_REF` or `INPUT_REPOSITORY` key (any case) in the
   workflow-level, job-level or checkout step's `env:` also fails, because it may override
   the input.
3. No `run:` block holds a `${{ }}` expression; pass values through `env:`.
4. No `secrets.*` other than `GITHUB_TOKEN` is used anywhere in the job or in
   workflow-level keys every job inherits; `secrets: inherit` fails. The word `secrets`
   inside a quoted string literal (`contains(github.event.pull_request.title, 'secrets')`)
   does not count.

Expressions may use the `.*` object filter as a path segment
(`contains(github.event.pull_request.labels.*.name, 'automerge')`).

Not covered: `${{ }}` expressions in `shell:`, in a container's or docker action's
`args:`/`options:`, and in `actions/github-script`'s `script:` input are not checked by
guard 3. Review those by hand.

A job that calls a reusable workflow fails, because its steps are not in the file. Each
failing property is one line in fork-guard's location format, followed by the job and the
property:

```
FAIL  dependabot-auto-merge.yml:104  job `auto-merge`: guard 4 (secrets): uses `secrets.AUTOMERGE_PAT`; only secrets.GITHUB_TOKEN is allowed
```

Exit codes are fork-guard's (0 pass, 1 fail, 2 usage), except that a repository with no
`pull_request_target` workflow passes. Every rule runs over every root (`--root` repeated
or `--repos-in DIR`). With more than one root, each line is prefixed with the repository
name, a `TOTAL: N repositories, M failed` line follows, and the exit code is the worst over
all roots. The passing fixture is a verbatim copy of
pulseengine/synth's `dependabot-auto-merge.yml`
(testdata/kapsel/scan/pull-request-target/SOURCE.txt).
