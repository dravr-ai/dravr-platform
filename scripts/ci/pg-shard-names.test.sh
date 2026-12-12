#!/usr/bin/env bash
# ABOUTME: Fixture test for the PostgreSQL lane's shards — runs the naming, proof, scope-base and packing steps lifted out
# ABOUTME: of ci-postgres.yml and asserts the matrix, the job names, the names asked for and the pack agree on one count.
#
# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) 2026 dravr.ai
#
# main's exact-tree skip and its scope base are looked up by job name. When the
# lane went from four shards to five, both lists kept asking for "1/4".."4/4"
# while the jobs were named "1/5".."5/5": a five-shard run could prove nothing
# and be no base, and main's lane ran whole with nothing red (carnet#1925). The names a job gets and
# the names a lookup asks for meet only inside GitHub, so this renders the first
# from the workflow file and reads the second from the steps themselves.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
WORKFLOW="${UNDER_TEST:-$ROOT/.github/workflows/ci-postgres.yml}"

WORK="$(mktemp -d)"
export WORK
trap 'rm -rf "$WORK"' EXIT

# The workflow is a config this repo hands to GitHub: the file is the data under
# test. Prints one line per disagreement and "checked <n> shards" at the end, so
# a checker that crashed or stopped early is never read as agreement.
cat >"$WORK/check.py" <<'PY'
import json, os, re, shutil, subprocess, sys, tempfile, yaml

with open(sys.argv[1]) as handle:
    doc = yaml.safe_load(handle)
# Parity: the weights refresh parses the job name and the shard header out of a
# run's log, and nothing at runtime joins its patterns to what the lane prints.
with open(sys.argv[2]) as handle:
    weights_script = handle.read()
build = doc["jobs"]["build-tests"]
shard_job = doc["jobs"]["postgres-tests"]
tmp = tempfile.mkdtemp(dir=os.environ["WORK"])
problems = []

def step(job, key, value):
    found = [s for s in job["steps"] if s.get(key) == value]
    if len(found) != 1:
        sys.exit(f"expected one step whose {key} is {value!r}, found {len(found)}")
    return found[0]

def run(script, env):
    path = os.path.join(tmp, "github_output")
    open(path, "w").close()
    full = {"PATH": os.environ["PATH"], "GITHUB_OUTPUT": path,
            **{k: str(v) for k, v in (doc.get("env") or {}).items()}, **env}
    # GitHub's default shell is `bash -e`. `set -u` makes a variable the lifted
    # text does not define fail here instead of reading empty.
    done = subprocess.run(["bash", "-euc", script], cwd=tmp, env=full, text=True,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    outputs, lines = {}, open(path).read().split("\n")
    while lines:
        line = lines.pop(0)
        if "<<" in line and "=" not in line.split("<<")[0]:
            key, end = line.split("<<", 1)
            body = []
            while lines and lines[0] != end:
                body.append(lines.pop(0))
            if not lines:
                sys.exit(f"output {key} never reaches its {end} delimiter")
            lines.pop(0)
            outputs[key] = "\n".join(body)
        elif "=" in line:
            key, value = line.split("=", 1)
            outputs[key] = value
    return done, outputs

def stub(name, body):
    path = os.path.join(tmp, "scripts", "ci", name)
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w") as handle:
        handle.write("#!/usr/bin/env bash\n" + body)
    os.chmod(path, 0o755)

EXPR = re.compile(r"\$\{\{\s*(.*?)\s*\}\}")

# The step that names the shards runs on every run, a skipped lane's included.
naming = step(build, "id", "shards")
if "if" in naming or "if" in build:
    problems.append("the step naming the shards is conditional: a skipped lane would leave the matrix nothing to read")
done, shard_outputs = run(naming["run"], {})
if done.returncode != 0:
    sys.exit(f"the naming step failed: {done.stdout}{done.stderr}")

# A count that is not a plain positive number must not name anything.
for bad in ("", "0", "06", "six"):
    if run(naming["run"], {"PG_SHARDS": bad})[0].returncode == 0:
        problems.append(f"the naming step accepts PG_SHARDS={bad!r}")

def step_env(spec):
    def value(match):
        output = re.fullmatch(r"steps\.shards\.outputs\.(\w+)", match.group(1))
        return shard_outputs.get(output.group(1), "") if output else ""
    return {k: EXPR.sub(value, str(v)) for k, v in (spec.get("env") or {}).items()}

# strategy.job-total counts every combination the matrix makes: another axis, an
# exclude or an include names the jobs by a total no lookup asks for, and an
# excluded shard's suites run nowhere.
axes = sorted(shard_job["strategy"]["matrix"])
if axes != ["shard"]:
    problems.append(f"the matrix holds {axes}, not shard alone: the job total is not the shard count")

# The matrix: a literal list, or fromJSON of a build-tests output.
matrix = shard_job["strategy"]["matrix"]["shard"]
if not isinstance(matrix, list):
    read = re.fullmatch(r"\$\{\{\s*fromJSON\(needs\.build-tests\.outputs\.(\w+)\)\s*\}\}", matrix)
    if not read:
        sys.exit(f"cannot read the shard matrix {matrix!r}")
    declared = build["outputs"].get(read.group(1), "")
    source = re.fullmatch(r"\$\{\{\s*steps\.shards\.outputs\.(\w+)\s*\}\}", declared)
    if not source or source.group(1) not in shard_outputs:
        problems.append(f"the matrix reads build-tests output {read.group(1)!r}, which is {declared!r}: no output of the naming step")
        matrix = []
    else:
        matrix = json.loads(shard_outputs[source.group(1)])
total = len(matrix)
if total == 0 or matrix != list(range(1, total + 1)):
    problems.append(f"the matrix is {matrix}, not 1..n")

def render(match):
    values = {"strategy.job-total": total, "matrix.shard": shard}
    if match.group(1) not in values:
        sys.exit(f"the job name reads {match.group(1)!r}, which this test cannot render")
    return str(values[match.group(1)])
names = []
for shard in matrix:
    names.append(EXPR.sub(render, shard_job["name"]))

# main's skip: every job of the lane and the full-suite marker proves it, and any
# one of them missing does not.
proven = step(build, "id", "proven")
lane_jobs = [f"{build['name']} -> The lane is the full suite", build["name"]] + names
marker = step(build, "name", "The lane is the full suite")
def skip_for(jobs):
    with open(os.path.join(tmp, "proven.txt"), "w") as handle:
        handle.write("".join(f"{job}\n" for job in jobs))
    stub("proven-on-branch.sh", "cat proven.txt\n")
    result, outputs = run(proven["run"], step_env(proven))
    if result.returncode != 0:
        sys.exit(f"the proof step failed: {result.stdout}{result.stderr}")
    return outputs.get("skip")
if skip_for(lane_jobs) != "true":
    problems.append(f"a branch run that passed {lane_jobs} does not skip main's lane: the proof asks for other names")
for missing in lane_jobs:
    if skip_for([job for job in lane_jobs if job != missing]) != "false":
        problems.append(f"main's lane is skipped with no proof of {missing!r}")
if skip_for([]) != "false":
    problems.append("main's lane is skipped with nothing proven")

# What decides that skip outside the scripts. GitHub alone evaluates these, so
# each is held to its text: a wider condition proves a lane that did not run, an
# inverted one or a lost wire skips every shard of a green run.
def holds(what, value, wanted):
    if value != wanted:
        problems.append(f"{what} is {value!r}, not {wanted!r}")
holds("the full-suite marker's if", marker.get("if"),
      "steps.proven.outputs.skip != 'true' && steps.lane.outputs.lane == 'full'")
holds("the proof step's if", proven.get("if"), "github.event_name == 'push' && github.ref == 'refs/heads/main'")
holds("build-tests' skip output", build["outputs"].get("skip"), "${{ steps.proven.outputs.skip }}")
holds("the shard job's needs", shard_job.get("needs"), "build-tests")
holds("the shard job's if", shard_job.get("if"), "needs.build-tests.outputs.skip != 'true'")

# main's scope base: the lookup asks for exactly the lane's jobs.
lane = step(build, "id", "lane")
stub("scope-base.sh", "printf '%s\\n' \"$@\" >asked.txt\n")
result, _ = run(lane["run"], step_env(lane))
if result.returncode != 0:
    sys.exit(f"the lane step failed: {result.stdout}{result.stderr}")
with open(os.path.join(tmp, "asked.txt")) as handle:
    asked = handle.read().splitlines()
wanted = ["ci-postgres.yml", build["name"]] + names
if sorted(asked) != sorted(wanted):
    problems.append(f"scope-base.sh is asked for {asked}, the lane's jobs are {wanted}")

# The pack: the packing command itself, over more suites than shards.
pack = step(build, "name", "Select, pack and build the lane's test binaries")["run"]
found = re.search(r"^\s*scripts/ci/pack-shards\.sh .*assignments\.tsv\"$", pack, re.M)
if not found:
    sys.exit("cannot find the packing command in the pack step")
# The step runs the repo's packer: the real script, beside the stubs above.
shutil.copy(os.path.join(os.path.dirname(sys.argv[2]), "pack-shards.sh"),
            os.path.join(tmp, "scripts", "ci", "pack-shards.sh"))
with open(os.path.join(tmp, "durations.tsv"), "w") as handle:
    handle.write("# header\n" + "".join(f"suite_{n}\t{n % 7 + 1}.5\n" for n in range(40)))
listing = " ".join(f"suite_{n}" for n in range(40)) + " unweighted"
result, _ = run(f"PACK=. DURATIONS=durations.tsv ALL_TESTS=({listing})\n" + found.group(0).strip(), {})
if result.returncode != 0:
    rows = []
    problems.append(f"the packing command failed: {result.stderr.strip()}")
else:
    with open(os.path.join(tmp, "assignments.tsv")) as handle:
        rows = [line.split("\t") for line in handle.read().splitlines()]
    if sorted(row[1] for row in rows) != sorted(listing.split()):
        problems.append(f"the pack assigned {len(rows)} suites of 41")
    packed = sorted({int(row[0]) for row in rows})
    if packed != matrix:
        problems.append(f"the pack fills shards {packed}, the matrix runs {matrix}")

# The header a shard prints, and the parser of the weights refresh that reads it
# and the job name out of the log.
tests = [s for s in shard_job["steps"] if "=== Shard " in s.get("run", "")]
if len(tests) != 1:
    sys.exit(f"expected one step printing the shard header, found {len(tests)}")
header = re.search(r'^\s*echo "=== Shard .*$', tests[0]["run"], re.M).group(0)
# The shard a job runs: its own assignment, rendered as GitHub renders it, and the
# command that reads that shard's suites out of the pack.
selected = re.findall(r"^\s*(SHARD=.*)$", tests[0]["run"], re.M)
if len(selected) != 1:
    sys.exit(f"expected one line choosing the shard, found {selected}")
selection = selected[0]
reading = re.search(r"^\s*mapfile -t SHARD_TESTS < <\((.*)\)$", tests[0]["run"], re.M)
if not reading:
    sys.exit("cannot find the command reading a shard's suites")
suites_command = reading.group(1)
line_re = re.search(r'r"(\^Database Tests [^"]*)"', weights_script)
header_re = re.search(r'^HEADER = re\.compile\(r"(.*)"\)$', weights_script, re.M)
if not line_re or not header_re:
    sys.exit("cannot find the log patterns in refresh-pg-shard-weights.sh")
for shard, name in zip(matrix, names):
    chosen = EXPR.sub(render, selection)
    result, _ = run(f"PACK=.\n{chosen}\n{suites_command}", {})
    mine = sorted(row[1] for row in rows if row[0] == str(shard))
    if result.returncode != 0 or sorted(result.stdout.split()) != mine:
        problems.append(f"shard {shard} runs {len(result.stdout.split())} suites that are not the {len(mine)} packed for it")
    result, _ = run(f"{chosen}\nLANE='full suite' SHARD_TESTS=(a b) TOTAL=9\n" + header, {})
    printed = re.match(header_re.group(1), result.stdout.rstrip("\n"))
    if result.returncode != 0 or not printed or printed.groups() != (str(shard), str(total), "2", "9"):
        problems.append(f"shard {shard} of {total} prints {result.stdout.strip()!r}{result.stderr.strip()}")
    logged = re.match(line_re.group(1), name + "\tstep\t")
    if not logged or logged.groups()[:2] != (str(shard), str(total)):
        problems.append(f"refresh-pg-shard-weights.sh does not read shard {shard} of {total} in {name!r}")

# One count: PG_SHARDS is written at the workflow level and nowhere below it. The
# lifted snippets above would not see a script or an env that overrides it, nor a
# line written to GITHUB_ENV, which every later step reads.
for job_id, job in doc["jobs"].items():
    for where, spec in [(job_id, job)] + [(f"{job_id} > {s.get('name')}", s) for s in job.get("steps", [])]:
        if any(re.fullmatch(r"(PG_)?SHARDS", k) for k in (spec.get("env") or {})) \
                or re.search(r"(?:^|[^A-Za-z0-9_$])(?:PG_)?SHARDS(?:=|<<)", spec.get("run") or ""):
            problems.append(f"{where} sets a shard count of its own")

for problem in problems:
    print(f"DISAGREE {problem}")
print(f"checked {total} shards")
PY

failures=0
pass() { echo "  ✅ $1"; }
fail() {
  echo "  ❌ $1"
  failures=$((failures + 1))
}
check() { python3 "$WORK/check.py" "$1" "$SCRIPT_DIR/refresh-pg-shard-weights.sh" 2>&1; }

echo "=== the workflow as it is"
code=0
out="$(check "$WORKFLOW")" || code=$?
case "$out" in
  *DISAGREE*) fail "the shard names, the pack and the matrix agree:"$'\n'"$out" ;;
  *"checked "[1-9]*" shards") if [ "$code" -eq 0 ]; then pass "the shard names, the pack and the matrix agree ($out)"; else fail "the check exited $code:"$'\n'"$out"; fi ;;
  *) fail "the check did not finish (exit $code):"$'\n'"$out" ;;
esac

# breaks <label> <expected disagreement> <text> <replacement>: a copy with the
# first <text> replaced must make the check disagree, for the stated reason.
breaks() {
  local label="$1" want="$2" copy="$WORK/broken.yml" out code=0
  if ! python3 - "$WORKFLOW" "$copy" "$3" "$4" <<'PY'; then
import sys
source, copy, old, new = sys.argv[1:5]
text = open(source).read()
if old not in text:
    sys.exit(f"the workflow no longer holds {old!r}")
open(copy, "w").write(text.replace(old, new, 1))
PY
    fail "$label — the mutation did not apply"
    return
  fi
  out="$(check "$copy")" || code=$?
  case "$out" in
    *"DISAGREE"*"$want"*"checked "*)
      if [ "$code" -eq 0 ]; then pass "$label"; else fail "$label — exit $code:"$'\n'"$out"; fi ;;
    *) fail "$label — wanted a disagreement saying '$want', got (exit $code):"$'\n'"$out" ;;
  esac
}

echo "=== a copy with another count"
python3 - "$WORKFLOW" "$WORK/other.yml" <<'PY'
import re, sys
text, written = re.subn(r'^  PG_SHARDS: "\d+"$', '  PG_SHARDS: "9"', open(sys.argv[1]).read(), flags=re.M)
if written != 1:
    sys.exit(f"PG_SHARDS is written {written} times at the workflow level")
open(sys.argv[2], "w").write(text)
PY
code=0
out="$(check "$WORK/other.yml")" || code=$?
if [ "$code:$out" = "0:checked 9 shards" ]; then
  pass "changing PG_SHARDS alone moves the matrix, the names, the lookups and the pack"
else
  fail "changing PG_SHARDS alone is not enough (exit $code):"$'\n'"$out"
fi

echo "=== a copy where they disagree"
# shellcheck disable=SC2016 # GitHub expressions and workflow text, not this shell's
{
breaks "the proof asks for a lane of four shards" "the proof asks for other names" \
  '          SHARD_JOBS: ${{ steps.shards.outputs.jobs }}
        run: |
          code=0
          proven=' \
  '          SHARD_JOBS: |-
            Database Tests (PostgreSQL 1/4)
            Database Tests (PostgreSQL 2/4)
            Database Tests (PostgreSQL 3/4)
            Database Tests (PostgreSQL 4/4)
        run: |
          code=0
          proven='
breaks "the proof forgets the shards" "skipped with no proof of 'Database Tests" \
  '            "$SHARD_JOBS")' '            "Build Test Binaries (PostgreSQL)")'
breaks "the scope base asks for a lane of four shards" "scope-base.sh is asked for" \
  'scope-base.sh ci-postgres.yml "${LANE_JOBS[@]}"' \
  "scope-base.sh ci-postgres.yml 'Build Test Binaries (PostgreSQL)' 'Database Tests (PostgreSQL 1/4)' 'Database Tests (PostgreSQL 2/4)' 'Database Tests (PostgreSQL 3/4)' 'Database Tests (PostgreSQL 4/4)'"
breaks "the matrix is a list of its own" "the pack fills shards" \
  '${{ fromJSON(needs.build-tests.outputs.shards) }}' '[1, 2, 3, 4, 5]'
breaks "the matrix reads an output nothing writes" "no output of the naming step" \
  'shards: ${{ steps.shards.outputs.matrix }}' 'shards: ${{ steps.lane.outputs.matrix }}'
breaks "the job name carries a literal total" "the proof asks for other names" \
  '${{ strategy.job-total }}' '5'
breaks "the pack fills a literal count" "the pack fills shards" \
  'pack-shards.sh "$PG_SHARDS"' 'pack-shards.sh 4'
breaks "the pack step sets its own count" "sets a shard count of its own" \
  '          PACK="$RUNNER_TEMP/pg-pack"
          mkdir' \
  '          PG_SHARDS=5
          PACK="$RUNNER_TEMP/pg-pack"
          mkdir'
breaks "a step writes a count to GITHUB_ENV" "sets a shard count of its own" \
  '          PACK="$RUNNER_TEMP/pg-pack"
          mkdir' \
  '          echo "PG_SHARDS=5" >> "$GITHUB_ENV"
          PACK="$RUNNER_TEMP/pg-pack"
          mkdir'
breaks "a step writes a count to GITHUB_ENV as a heredoc" "sets a shard count of its own" \
  '          PACK="$RUNNER_TEMP/pg-pack"
          mkdir' \
  '          printf "PG_SHARDS<<E\n5\nE\n" >> "$GITHUB_ENV"
          PACK="$RUNNER_TEMP/pg-pack"
          mkdir'
MATRIX='        shard: ${{ fromJSON(needs.build-tests.outputs.shards) }}
'
breaks "the matrix has another axis" "not shard alone" "$MATRIX" "$MATRIX        db: [a, b]
"
breaks "the matrix excludes a shard" "not shard alone" "$MATRIX" "$MATRIX        exclude: [{shard: 6}]
"
breaks "the matrix includes a shard" "not shard alone" "$MATRIX" "$MATRIX        include: [{shard: 7}]
"
breaks "the marker runs on a smoke lane" "the full-suite marker's if" \
  " && steps.lane.outputs.lane == 'full'" ""
breaks "the proof runs on a branch" "the proof step's if" \
  "if: github.event_name == 'push' && github.ref == 'refs/heads/main'" "if: github.event_name == 'push'"
breaks "the skip output reads another step" "build-tests' skip output" \
  'skip: ${{ steps.proven.outputs.skip }}' 'skip: ${{ steps.lane.outputs.skip }}'
breaks "the shard job needs nothing" "the shard job's needs" '    needs: build-tests
' ''
breaks "the shards run only on a skipped lane" "the shard job's if" \
  "if: needs.build-tests.outputs.skip != 'true'" "if: needs.build-tests.outputs.skip == 'true'"
breaks "every job runs shard 1" "suites that are not the" \
  'SHARD=${{ matrix.shard }}' 'SHARD=1'
breaks "every job reads shard 1 out of the pack" "suites that are not the" \
  '-v s="$SHARD" '"'"'$1 == s { print $2 }' '-v s=1 '"'"'$1 == s { print $2 }'
breaks "a shard prints a literal total" "prints '=== Shard 1/5" \
  'Shard $SHARD/$PG_SHARDS (' 'Shard $SHARD/5 ('
breaks "a skipped lane writes no matrix" "conditional" \
  '        id: shards
' \
  "        id: shards
        if: github.ref != 'refs/heads/main'
"
}

echo ""
if [ "$failures" -gt 0 ]; then
  echo "❌ pg-shard-names.test.sh: $failures case(s) failed"
  exit 1
fi
echo "✅ pg-shard-names.test.sh: every case passed"
