# Job files

A tool that runs jobs on a PC, such as tests or builds in a queue, can show them in Claude Dock. It writes a file that describes its jobs. The dock on that PC reads the file and passes the jobs on to the docks of other PCs that are connected to it. The panel shows them in the details of the PC.

This page is the complete description of the file. The dock only reads it. It never starts, stops or changes a job.

## Where the file goes

`%LOCALAPPDATA%\ClaudeDock\jobs\<tool>.json`, on the PC where the jobs run. Each tool has its own file. The name before `.json` can have up to 64 letters, digits, `-` and `_`. Create the folder if it is missing.

Write the whole file under another name that doesn't end in `.json`, and then rename it over the old one, so that the dock never reads half a file. The dock looks at the folder every 2.5 seconds. Write the file whenever a job changes. It doesn't have to be written while nothing changes. A file that can't be used for about 10 seconds counts as empty.

While the file exists, the panel shows the number of running jobs on that PC's button, also when it is 0. Keep the file, with an empty `jobs` list, while there is nothing to do. Otherwise the button changes its width each time your queue starts or ends. Delete the file when the tool is removed.

If your tool runs as administrator, don't let it write here with those rights. Every program of the user can change this folder, for example into a link to a protected folder, where the tool would then create its file. Write the file from a process with the user's normal rights, or check that neither `ClaudeDock` nor `jobs` is a link (a reparse point) before you write.

## What is in it

UTF-8 without a byte order mark, at most 1 MB:

```json
{
  "schema": 1,
  "written": "2026-01-15T10:05:00Z",
  "runner": {"pid": 1234, "started": "2026-01-15T09:00:00.123Z"},
  "jobs": [
    {
      "id": "20260115-100000-1",
      "name": "Nightly tests",
      "kind": "test",
      "state": "running",
      "added": "2026-01-15T10:00:00Z",
      "started": "2026-01-15T10:01:00Z",
      "ended": null,
      "for": "Fix the login page",
      "session_id": "5f0c0000-0000-0000-0000-000000000000",
      "card": {"name": "Example Card 9000"},
      "timing": false,
      "reason": null
    }
  ]
}
```

Every time is in ISO 8601 with a time zone.

| Field | Meaning |
|---|---|
| `schema` | Required. 1 for this version. The dock ignores a file with another number. |
| `written` | When the file was written. |
| `runner` | The process that runs the jobs: its id and the time at which Windows created it, exact to the second or better. When no such process exists, the dock shows running jobs as interrupted. `null` means that no process runs jobs now. Leave the field out if you can't say, and running jobs then count as running. |
| `jobs` | Required. The dock shows them in this order, after the failed ones. |

Each job:

| Field | Meaning |
|---|---|
| `id` | Required. Up to 64 letters, digits, `-` and `_`. Never use it again for another job, because the dock remembers which failures the user cleared. |
| `state` | Required. `waiting`, `running`, `done`, `failed` or `canceled`. Another word is shown as it is. |
| `name` | What the user reads. Without it, the dock shows `kind`, or else the id. |
| `added`, `started`, `ended` | Times, or null. |
| `for` | Who asked for the job, for display. |
| `session_id` | The id of the Claude session that asked for it, on any PC. Claude Code gives it to its programs as `CLAUDE_CODE_SESSION_ID`. The session then shows the job, and muting the session also silences the job. |
| `card` | The graphics card that the job uses, as an object with a `name`. |
| `timing` | True for a job that measures time, so other work on the PC would disturb it. |
| `reason` | Why it failed, in one short line. |

The dock ignores fields that it doesn't know. It cuts every text at 200 characters, and shows at most 200 jobs of up to 20 files. Jobs that are done or canceled aren't shown. A failed job is shown for 24 hours after it ended.

The texts are shown on other PCs, so put no secrets into them.
