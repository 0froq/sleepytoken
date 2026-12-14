# Changelog

## Unreleased

- README: the config example shows `reserve_percent` (keep a share of the window for the morning, `0` turns it off) and `sessions` (the folders a custom agent's session files are read from), and the Config section says what `~/.sleepytoken` holds and that `SLEEPYTOKEN_HOME` moves it (#220, #224, #246 by @MikeFTV).
- Markdown notes: an Obsidian vault synced with git, with both `.obsidian` and `.git` in it, is read when it sits inside a notes folder. Before, the `.git` folder made it look like a code project, so it was skipped. Notes in the templates folder set in `.obsidian/templates.json` are skipped, so a template like `- [ ] {{title}} follow-up` is no longer listed as an idea (#211, #212, #245 by @qinghuanandejiangshi).
- TODO comments in a file with a non-ASCII name get its name as on disk, like `src/über.rs:1`, instead of `"src/\303\274ber.rs":1`. The limit of 15 TODO comments per repository now counts the ones that are kept, so short comments at the top of a repository, which are skipped, no longer hide the real ones further down (#209, #210, #244 by @qinghuanandejiangshi).
- A custom agent given by path, like `command = ["~/bin/my-agent"]` or `./bin/my-agent`, shows as `not installed` on macOS and Linux when the file has no execute bit, as an agent found on `PATH` does. Before, `status` showed it as installed, and each run then failed with `Permission denied` (#217, #243 by @qinghuanandejiangshi).
- `sleepytoken config` marks a `limit_patterns` entry that is not a valid regex, like `(not a valid regex: no juice left (plan: free)`, in amber after the pattern count. Before, it counted the pattern as if it were used, while the night dropped it without a word (#213, #242 by @qinghuanandejiangshi).
- `sleepytoken init` names a notes folder once when two spellings lead to it, like `~/notes` and `~/Notes` on macOS, or a link: `# Found notes in ~/notes:`. Before, it listed `~/notes, ~/Notes`, in its output and in the comment of the starter config (#216, #241 by @qinghuanandejiangshi).
- `run --for` takes long unit names, like `--for 2hours`, `--for 90mins` or `--for 1hour30mins`, as limit messages do: `sec`, `second`, `min`, `minute`, `hr`, `hour` and `day`, with or without an `s`. Before, only `s`, `m`, `min`, `h` and `d` were known, so `--for 2hours` was refused while `--for 90min` worked (#221, #240 by @openagents-bot).
- `reserve_percent` under `[agents.<name>]` must be between 0 and 100, like `--reserve`: `sleepytoken run` and `sleepytoken config` fail with `[agents.codex] reserve_percent must be between 0 and 100 (got 101)`. Before, `config` showed `reserve 101%`, and at night an agent that reports its budget left was always held back for the morning, so it never ran. `save_at_percent` is checked the same way (#214, #226 by @cykaan).

## 1.1.0 (2026-12-14)

- A custom agent whose command has a folder in it, like `./bin/my-agent`, is found from the folder sleepytoken was started in and run by its full path. Before, `status` showed it as installed, but each run started in the task folder and failed with `No such file or directory` (#232).
- Repository note files are found whatever their case, like `todo.md` or `Ideas.md`, and their location uses the name on disk. Before, only the upper-case names were looked up: on Linux `todo.md` was not read as a note, and on macOS its lines counted twice, once at a `TODO.md` path that does not exist (#208).
- Azure OpenAI's limit line, `Please retry after 6 seconds.`, sets the wake-up six seconds on, and `try again after 2 minutes` is read the same way. Before, `retry after` was not read, so the night waited `retry_minutes` instead. Qwen's `retry after the reset time`, with no span, is still not a wait (#229).
- `run --agents codex` with `[agents.codex] enabled = false` in the config fails with `'codex' is disabled in the config (enabled = false) in --agents`. Before, it said `unknown agent 'codex'`, though `sleepytoken config` shows codex as `disabled`. A name the config does not know still gets the `unknown agent` message (#231).
- `run --out=~/nights` writes to `$HOME/nights`, like `out = "~/nights"` in the config. Before, the shell left a `~` after `=` as it was, so a folder named `~` was made in the current directory. A path without `~` is used as is (#230).
- `sleepytoken config` marks a `picker` that names no agent, like a mistyped `picker = "codx"`, with `(unknown agent, not used)`. Before, it showed the name as if it were applied, while the night passed it over and let the usual order choose the agent that picks the work (#222, #227 by @cykaan).
- `sleepytoken config` fails on `max_tasks = 0` with the same error as `sleepytoken run` (`max_tasks must be at least 1`). Before, it showed `budget 0 tasks` as if the file were fine, and the night then failed at bedtime (#215, #228 by @cykaan).
- `retry_minutes = 0` in the config fails with `retry_minutes in config must be at least 1`, in `sleepytoken run` and `sleepytoken config`, like `run_minutes = 0`. Before, `config` showed `0m retry` as if the file were fine, and an agent that hit a limit without a reset time was asked again at once, all night (#223, #225 by @cykaan).
- Task folder names keep accented Latin letters as plain ones, so `Çeviri dosyalarını güncelle` becomes `ceviri-dosyalarini-guncelle` instead of `eviri-dosyalar-n-g-ncelle`, and `Straße` becomes `strasse`. A title with no Latin letters still gives `task` (#218).
- The grill step marks each answer with its source, and an answer nothing in your notes, sessions or files backs as `Source: guess`. The morning report opens with a *Guessed answers* section listing those questions per task, with what would settle each one, and the summary line says how many there are to check (`2 guesses to check`). Before, a guess read like any other answer in `GRILL.md`.
- Repositories reachable under two names, like `~/code` and `~/Code` on macOS, or through a link, are found once, so each TODO comment counts as one mention instead of two (#98).
- Ideas hide more kinds of keys as `[redacted]`: temporary AWS keys (`ASIA…`, like `AKIA…`), Stripe secret and restricted keys (`sk_live_…`, `sk_test_…`, `rk_live_…`, `rk_test_…`), GitLab personal access tokens (`glpat-…`) and Hugging Face tokens (`hf_…`). The test keys are now written in two halves, so secret scanners run on the repository find no AWS key in it (#67, #199 by @cykaan).
- Copilot's limit line, `Rate limited. Pausing 2 pending messages for 5 minutes before continuing.`, sets the wake-up five minutes on. Before, the wait was not read, so the night waited `retry_minutes` instead. `for` without the pause, as in `Ran the tests for 5 minutes.`, is still not a wait (#198 by @cykaan).
- `run --for 1h --until 07:00` fails with `the argument '--for <DURATION>' cannot be used with '--until <UNTIL>'`. Before, `--until` was dropped without a word and the night ran for the `--for` duration. `--for` with `wake` in the config still runs for the duration (#197 by @cykaan).
- `run --agents codx` fails with `unknown agent 'codx' in --agents (known: claude, codex, …)` before the night starts, so a typo no longer waits out `--at` first. Before, it said `no coding agent found on PATH (looked for claude, codex, …)`, as if no agent were installed. An `--agents` list of known agents that are all missing says `no agent in --agents is on PATH` (#196 by @cykaan).
- `sleepytoken status --json` and `sleepytoken report --json` print JSON for scripts, like `ideas --json`: each agent with whether it is installed, the percent left (5-hour and weekly), the reset and blocked-until times and its note, plus the pinned and remembered task counts; and the night folder with the text of its `REPORT.md`. The plain output is unchanged (#93).
- A `.zst` session file is skipped when it unpacks to more than the size cap, like a plain file over the cap. Before, only the packed size was checked, so a small archive could unpack to gigabytes in memory. `sleepytoken run` also stops on `SIGTERM` or `SIGHUP` (from `kill`, `timeout`, launchd or systemd) the way it does on Ctrl-C, instead of exiting at once (#67).
- Ideas keep long file paths and names, like `src/components/dashboard/RevenueChartWidget.tsx` or a long kebab-case or snake_case name, instead of showing them as `[redacted].tsx`. A run of 40 or more key-like characters is only hidden when it has a digit in it, as keys, base64 and commit hashes do.
- Retry waits written without spaces, like OpenAI's `Please try again in 6m0s.`, `1m12.5s` and `250ms`, or `try again in 1h30m`, set the wake-up. Before, a unit followed straight by a digit (`h3`, `m0`) did not match, so the night waited `retry_minutes` instead.
- Codex's message after it gives up on `429 Too Many Requests`, `Try again at 2026-12-14 09:00:05 UTC.`, sets the wake-up to that time, turned into local time. Before, the date was not read, so the night waited `retry_minutes` instead. A date and time without `UTC` (or `Z`) is still left alone, as its zone is unknown.
- Codex limit messages with a date, like `try again at Dec 14th, 2026 9:00 AM.`, set the wake-up to that time. Before, the `th` (or `st`, `nd`, `rd`) after the day kept the date from matching, so the night waited `retry_minutes` and asked again. The year Codex writes is now used instead of guessed.
- Markdown notes: lines inside an Obsidian comment (`%% ... %%`) or an HTML comment (`<!-- ... -->`), on one line or across several, are skipped, as neither is shown in the note. Before, a `- [ ]` box or an `Idea:` line in a comment block was listed as an idea, with the closing `%%` glued on. A `%%` or `<!--` inside a fenced block (its info string included) or in front matter opens nothing, and Apple Notes, which are plain text, keep both as written.
- Markdown notes: Logseq tasks are read. A block that starts with `TODO`, `DOING`, `LATER`, `NOW` or `WAITING`, like `- TODO Write the post about the night runner`, is an open task, as a `- [ ]` box is; `DONE` and `CANCELED` blocks are closed. Before, only `- [ ]` boxes and `TODO:` lines with a colon were read, so a Logseq journal's tasks were never seen.
- Markdown notes: unchecked tasks and `Idea:` lines inside blockquotes and Obsidian callouts now appear in `sleepytoken ideas` (#128).
- Markdown notes skip Logseq's internal `logseq/` folder when it contains `config.edn`. Copies in `bak/` and `version-files/` no longer inflate mention counts or bring back completed tasks (#96).
- `ideas` now reads TODO and FIXME comments in active linked Git worktrees. Before, it counted those worktrees as repositories but skipped their comments (#97).
- `sleepytoken config` marks each `markdown`, `org` or `repos` entry that does not exist with `(not found)`, like a mistyped `~/note` for `~/notes`. Before, it showed the path as if it were read, while the sources skipped it without a word (#135).
- `sleepytoken config` marks an `[agents.<name>]` table that does nothing with `(unknown agent, no command)`: a mistyped built-in like `[agents.gemeni]`, or a custom agent without a `command`. Before, it showed the table as applied while the night ignored it (#134).
- A custom agent whose command starts with `~/`, like `command = ["~/bin/my-agent", "{prompt}"]`, is found and runs, like `~` everywhere else in the config. Before, `status` showed it as `not installed` and the night skipped it (#103).
- Bear: only notes changed in the last four months (120 days) are read, as the README says and as for Apple Notes. Before, an open box in a note from years ago was still listed (#95).
- A package with a version in an idea, like `react@18.3.1` or `next@14.2.5`, is kept instead of shown as `[redacted]`: an email address is only hidden when it ends in a top-level domain of letters, like `.com` or `.io`. `team@example.com` is still redacted (#166).
- Markdown notes: the lines of YAML front matter, the closing `---` included, are skipped. Before, a `next:` key, as in daily note templates, was listed as an idea with the closing `---` and the first line of the note glued on (#167).
- `run --at 7pm` fails with `start time "7pm" is not HH:MM`. Before, a bad `--at` said `wake time`, the same as a bad `--until` or `wake` in the config, which still do (#165).
- The morning report says `1 agent`, `1 run` and `1 limit hit` for a count of one, in `REPORT.md`, the `good morning` line and the notification. Before, it said `1 agents`, `1 runs` and `1 limits hit` (#146).
- `run --for 0m` (or `0h`, `0s`) fails with the `--for takes a duration like 6h, 90m or 1h30m` error before the night starts. Before, it set the wake time to now and stopped with "the wake time has already passed", though no wake time was given. `0h30m` is still 30 minutes (#152).
- `run --for 6h` shows the night as `(6h 0m)` instead of `(5h 59m)`: the span on the night's first line is rounded to the nearest minute, as the start is taken a few milliseconds after the wake time is set (#145).
- `sleepytoken ideas | head` (and `ideas --json | head`) stops quietly when the reader closes the pipe, like `status` and `replay`. Before, a list longer than the pipe buffer panicked with `failed printing to stdout: Broken pipe` (#148).
- Org notes: statistics cookies like `[1/3]`, `[50%]`, `[/]` or `[%]` are dropped from heading titles, so `* TODO Ship the checklist generator [1/3]` is listed as `TODO: Ship the checklist generator` and keeps the same text as the counter moves. Other brackets, like `[draft]` or a link, stay (#151).
- README: the config example has `out` (where the night folders go), `days` (how far back sources are read), `retry_minutes` (the wait after a limit message with no reset time) and `notify_url` (where the morning summary is sent, `https://` or `http://` only) (#136).
- `sleepytoken config` fails on `run_minutes = 0` with the same error as `sleepytoken run` (`run_minutes in config must be at least 1`). Before, it showed `0m/run` as if the file were fine, and the night failed at bedtime (#133).
- `sleepytoken report` and `replay` with a folder that does not exist, like a mistyped night, say `no night folder at <path>`. Before, they said the night may still be running, or had no events (#132).
- `--help` describes `ideas --limit` (how many ideas to show), the `<TEXT>` of `pin` (the task for the next night) and the `[NIGHT]` of `report` and `replay` (a night's folder, like `~/sleepytoken/2026-12-08`, the latest night when left out). A test fails on any argument without help (#130).
- Markdown notes: lists under headings like `## TODOs`, `## To-do` or `## To-Dos` are read as ideas, as under `## TODO`. Before, the plural and the hyphen kept the heading from matching (#129).
- `sleepytoken pin " "` fails with `nothing to pin` instead of queueing an empty task, and `status` no longer counts a blank `- ` line as pinned for tonight (#131).
- Markdown notes: `+ TODO: ...` and numbered lines like `1. Idea: ...` or `1) Idea: ...` are listed as ideas, like `- TODO: ...`. Before, only `-` and `*` lines were, unless they sat under a heading like *Ideas* (#116).
- `run --max-tasks 0` (or `max_tasks = 0` in the config) fails with `max_tasks must be at least 1` before the night folder is made, instead of finding ideas and then saying there is nothing to work on (#147).
- Markdown notes: a heading underlined with `===` or `---`, like `Ideas` over `-----`, is read like `## Ideas`, so the list under it is listed. Before, those ideas were skipped. A `---` after a blank line is still a rule (#118).
- An agent ended by a signal is reported as `killed by signal 9` instead of `exit -1` (on Unix), and an agent that printed nothing no longer leaves a trailing `: ` after `exit 3` (#108).
- Markdown notes: a task cancelled as `- [-]`, the way Obsidian writes it, is skipped like a done `[x]` box, also with `+` and `1.` list markers. Before, under a heading like *Ideas* it was listed as an idea, box and all (#94).
- A wait in fractional seconds, like Gemini's `Please retry in 15.002899939s.`, is now read and rounded up to whole seconds, so the agent waits 16 seconds instead of the default 45 minutes (#107).
- `sleepytoken run --run-minutes 60` sets the longest single agent run for one night, instead of `run_minutes` in the config, and `--reserve 20` keeps 20% for the morning on agents that report how much is left. The night's first line shows the window, minutes per run and the task cap; each run's line shows the time left before wake; `status` shows how long until a limit resets and each agent's reserve (#62, #64 by @qinghuanandejiangshi).
- A pick whose kind is written `Research`, `FIX` or ` build ` is kept as `research`, `fix` or `build`, instead of becoming a build task. Unknown kinds still become build (#149).
- Markdown notes: task boxes written as `+ [ ]` or `1. [ ]` are read as ideas, like `- [ ]`, and their `[x]` forms are skipped as done. Before, they were glued onto the idea above (#74).
- `sleepytoken config` says when `notify_url` will be ignored because it has no `https://` or `http://`, instead of showing it as if it worked (#77).
- `sleepytoken init` leaves `sources.markdown` commented out and says which note folders it found. Writing them replaced the default folders, so Obsidian, Logseq and Claude's memory files were no longer read (#69).
- `sleepytoken init` writes `reserve_percent` only for agents that report how much is left (Codex and Antigravity CLI). It no longer writes one for Claude, where it did nothing (#68).
- Errors are printed to stderr, so `sleepytoken ideas --json > file` no longer writes an error into the file, and `2>/dev/null` hides them (#71).
- `sleepytoken pin "continue <folder>"` fails with `no task to continue at <folder> (it has no TASK.md)` when the folder is not a task folder, instead of queueing a new task called `continue ...`. Nothing is written to the queue (#150).
- An empty `NO_COLOR=` no longer turns colors off; only a non-empty value does, as https://no-color.org says (#72).
- Markdown notes: a tag line like `#work` or `#project/sleepytoken` is no longer read as a heading, so the ideas under `## Ideas` that follow it are kept. A heading needs a space after its `#` marks, or nothing else on the line (#73).
- Markdown notes in a folder reachable under two names, like `~/notes` and `~/Notes` on a case-insensitive disk, or through a link, are read once instead of counting as two mentions (#70).
- Markdown notes saved as `.markdown`, or with the extension in capitals like `TODO.MD`, are read; before, only `.md` was (#75).
- `--for` accepts combined durations like `1h30m` or `1d6h`, and units in any case (`6H`, `2Min`).
- Copilot CLI: checked its headless command against Copilot CLI 1.0.124 (it is right). Its rate-limit messages "You've hit the rate limit for this model", "You've reached your weekly rate limit" and "Rate limited. Pausing ..." now count as hitting the limit.
- Windows: Gemini CLI, Qwen Code and OpenCode sessions are read as idea sources, and Claude Code subagent transcripts are skipped. The folder filters were written with `/` and never matched a Windows path.
- Windows: agents installed with npm (Codex, Gemini CLI, Qwen Code and others) start. sleepytoken found the shell script npm puts next to each `.cmd` launcher, which Windows cannot run, and a `.cmd` cannot take a prompt with line breaks; it now runs `node` on the agent's script.
- OpenCode, Qwen Code and Aider: checked their headless commands against OpenCode 1.19.6, Qwen Code 0.29.9 and Aider 0.86.2 (all right). Their limit messages "Free usage exceeded", "Insufficient credits with the API provider" and OpenAI's "exceeded your current quota" now count as hitting the limit.
- Droid, Amp, Goose and Crush: checked their headless commands (Factory Droid, Amp, Goose, Crush docs and `--help`). Droid now runs at `--auto medium` instead of `high`: `high` also allows force pushes, `medium` blocks them. Medium still allows an ordinary `git push`, so only the prompt asks Droid not to push. Goose "credits exhausted" and Amp "used up your usage balance" now count as hitting the limit; Droid's and Crush's messages already did.
- An agent that says "Fixed #429" or "reviewed PR 429" is no longer counted as hitting its usage limit: a bare `429` no longer counts, only as an HTTP status (`error 429`, `status: 429`, `HTTP/1.1 429`, `"code": 429`) (#104).
- Linux and Windows stay awake for the night, as macOS already did: `systemd-inhibit` on Linux (skipped quietly when it is missing) and `SetThreadExecutionState` on Windows. The hold ends with the night or on Ctrl-C.
- Gemini CLI: set `daily_requests` under `[agents.gemini]` to your account's daily request limit and `status` shows an estimate of what is left, counted from the replies in its session files over the last 24 hours. Gemini stores no quota on disk, so without the setting it still shows no usage report.
- Windows: when a run's time is up or you press Ctrl-C, the agent and every tool it started are stopped, not just the agent. They are held in a Job Object, as process groups do on macOS and Linux.
- Homebrew: `Formula/sleepytoken.rb` installs the macOS and Linux release binaries, and every release now ships a matching `sleepytoken.rb` made by `scripts/homebrew-formula.mjs` (#24, #36 by @qinghuanandejiangshi).
- `run --dry-run` no longer creates or removes folders under `--out`. A real run skips existing dated folders even if they have no `events.jsonl` (#66).
- Gemini and Qwen Code no longer stop for the night when a reply only mentions a quota: they use the same narrower quota patterns as Antigravity (`quota limit`, `quota reached`, `out of quota`, `insufficient quota`) (#105).
- `sleepytoken status | head` no longer panics when the pipe closes early. The status lines now use the same quiet exit on a broken pipe as `replay` (#111).
- Releases: when the version is already on npm, the release workflow compares the published binaries with the ones it built and fails if they differ. Before, it passed without checking, so npm could ship macOS binaries other than the GitHub release and Homebrew (#112).
- README: the sources table has an Apple Reminders row (open reminders from every list, skipping ones due in the past week), and the Markdown row names all six repository note files: `TODO.md`, `IDEAS.md`, `ROADMAP.md`, `BACKLOG.md`, `NOTES.md` and `PLAN.md` (#102).
- README: the Commands table lists `sleepytoken init` (`--yes` for no questions, `--force` to overwrite) and `sleepytoken config`, and the Config section says `init` writes a starter file and `config` checks it (#101).
- `sleepytoken config` shows `daily_requests` as `1000 requests/day` on the agent's line. Before, an agent that set only `daily_requests`, like the Gemini example in the README, got no line at all (#117).
- Claude no longer stops for the night when a reply mentions "a 1-hour limit" or "the 24-hour limit". Its real message, `5-hour limit reached`, is still caught by the common patterns (#106).
- macOS and Linux: a file on `PATH` without the execute bit, like a leftover from an old install, no longer hides a working agent further down `PATH`. The lookup skips it as a shell does; before, `status` showed the agent as installed and every run failed with `Permission denied` (#109).
- Session prompts keep code like `Option<String>` and comparisons like `a <b`. Before, anything that looked like an opening tag was cut out, up to the next `>` or to the end of the message; now a tag block is removed only when its closing tag is there or the tag closes itself (#110).
- `sleepytoken init` refuses a notify URL without `https://` or `http://`, like `ntfy.sh/my-topic`, and writes no config, since such a URL is never called. The question now shows a full URL as its example (#99).
- `sleepytoken config` marks a name in `sources.only` or `sources.skip` that is no known source or agent, like `only: markdwon (unknown source)`. Before, a typo in `only` turned every source off and nothing said so (#100).

## 1.0.4 (2026-12-08)

- README: tasks you give it don't have to be code. Posts, docs or a demo video end up as files, and nothing is ever posted for you.

## 1.0.3 (2026-12-08)

- README: a Sponsors section with CodeRabbit, Atak Domain and individual sponsors.
- The demo GIF shows the current version.

## 1.0.2 (2026-12-08)

- README: the demo GIF now shows `sleepytoken run --until 07:30`, the command you would actually type.
- The social preview credits Rust Anything.

## 1.0.1 (2026-12-08)

- README: the logo is centered and the intro is shorter, so the package pages on npm and crates.io match GitHub.

## 1.0.0 (2026-12-08)

First version.

- `sleepytoken run`: mines your ideas, lets an agent pick tonight's work, grills each idea and answers itself into a SPEC.md, then builds it. Every installed agent works in parallel until its usage limit, and hands the task to the next agent when it stops.
- Agents: Claude Code, Codex, Gemini CLI, Grok CLI, Cursor, Copilot CLI, OpenCode, Qwen Code, Droid, Amp, Goose, Crush, Aider, and any command you add in the config.
- Usage: reads Codex's 5-hour and weekly windows from its session files, and Claude's limit and reset time from its own logs. Every agent stops on its limit message.
- Idea sources: sessions of every agent above, markdown notes (Obsidian, Logseq, plain folders, Claude memory), Bear, Apple Notes, TODO comments in your own repos, aider history, GitHub issues, Notion, Linear and Jira.
- `ideas`, `status`, `pin`, `report`, and `replay` for screen recordings.
