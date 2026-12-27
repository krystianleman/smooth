# The System page of the settings

Whoever sets Smooth up on a computer may also change Windows there, with scripts of their own. Smooth does not know what they do. It shows how things
are and has the buttons that apply and undo it. Without the list described here there is no such page.

## The list

`system.toml`, in UTF-8, in the folder of `smooth.exe`:

```toml
[[item]]
name = "Scheduled scans"
about = "Windows no longer scans the whole disk by itself"
script = 'modules\scans.ps1'
modes = ["Stan", "Zastosuj", "Cofnij"]
admin = true
warn = "Are you sure?"

[[item]]
name = "Back to Windows"
program = 'w11l.exe'
args = ["przywroc"]
button = "Go back"
when = "shell"
```

| Key | Meaning |
|---|---|
| `name`, `about` | What the page says. Shown as they are, in whatever language they are written |
| `script` | A PowerShell script |
| `modes` | What it can be asked for: `Stan` (how things are), `Zastosuj` (apply), `Cofnij` (undo), `Aktualizuj` (update Windows now). It is started with `-Stan` and so on |
| `program`, `args`, `button` | Instead of a script: a program, what it is started with, and the text of its only button |
| `admin` | Changes need an administrator, so Windows asks first. `Stan` never does |
| `warn` | Shown before `Zastosuj` or the program, which then has to be confirmed |
| `when` | `"explorer"`: only with Smooth beside Explorer. `"shell"`: only in its place. Left out: always |

`name`, `about`, `warn` and `button` can be in several languages: `name = { en = "Scans", pl = "Skany" }`. Smooth takes its own language, otherwise
English.

Paths start from the folder of the list, or are whole. An entry whose file is not there is not shown. An entry with a mistake costs only itself.

## The scripts

Windows PowerShell 5.1 runs them, unseen, one process each. The variable `W11L_LANG` has the language to answer in,
such as `en` or `pl`; programs get it too. What counts is the exit code:

| Code | `Stan` | Everything else |
|---|---|---|
| 0 | All of it is applied | Done |
| 1 | Not all of it. Lines that begin with `[TAK]` and `[NIE]`, or `[YES]` and `[NO]`, are counted: “3 of 5” | It did not work |
| 3010 | Applied, but complete only after a restart | Done, the same |
| Others | Could not be checked | It did not work |

When it did not work the page shows the line that begins with `[ODMOWA]`, `[REFUSED]` or `[FAIL`, or else the last one. `Stan` may take 90 seconds. Nothing else
has a limit, and it goes on when Smooth closes.

If Smooth itself does not run as administrator, a change with `admin` opens a window of PowerShell, which stays open when something went wrong.

Keep the scripts where only administrators can write, such as Program Files. Nothing runs as administrator if someone else could have changed the file,
something beside it, or the folders on the way to it; the page then says so. The one exception is a Smooth that itself runs as administrator from such an
open place: whoever could change the scripts could change Smooth as well.
