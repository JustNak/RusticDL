# Record a speed and disk log

This is a hidden log for one download. It is off unless you turn it on for a single launch. Nothing in the window changes. The program writes one spreadsheet file (CSV) and updates it about ten times a second, saving it to disk at least once a second. If the app closes suddenly, the file still has the rows up to the last save.

The file records the speed and time remaining shown in the window, the bytes received from the network, the bytes written to the file, and the bytes flushed to disk. It records each connection the same way. It stores the server name only. It does not store the rest of the link, a password, or a token.

## 1. Download the build

1. Open the GitHub Actions run for this change (the draft pull request's checks, or the Actions tab).
2. On the run page, scroll to **Artifacts**.
3. Download **rusticdl-windows-x64**.
4. Unzip it. Inside is `rusticdl.exe`. Put that file in a folder you can find, for example `C:\Users\you\Downloads\rusticdl`.

## 2. Turn the log on and start the app

The switch lasts only for the window you start the app from. It is not saved.

Replace `<path>` with the folder that contains `rusticdl.exe`. For example, if you unzipped it to `C:\Users\you\Downloads\rusticdl`, that folder is the path.

PowerShell:

```powershell
$env:RUSTICDL_DIAG=1; & "<path>\rusticdl.exe"
```

Command Prompt (`cmd.exe`):

```bat
set "RUSTICDL_DIAG=1" && "<path>\rusticdl.exe"
```

Leave that window open while you download. Starting the app from the Start menu or a desktop shortcut does not turn the log on.

If a console is attached, the app prints one line with the full path of the new file: `rusticdl: diagnostic log: ...`. The usual window does not show that line. You do not need it. The folder in the next step is where the file is.

## 3. Reproduce the download

Start the same download that slows down for 8–10 seconds. Leave it running for about 2 minutes. You can copy the log file while the download is still going. The program saves it about once a second.

## 4. Find the file

1. Open File Explorer.
2. Click the address bar.
3. Paste this and press Enter:

```text
%LOCALAPPDATA%\RusticDL\diag
```

The file name looks like `diag-20261203-140501-` followed by the download's id and `.csv`. If you ran more than one download, the newest time in the name is the newest file. Send that file.

## 5. Turn the log off

Close RusticDL. The next time you open it from the Start menu, a shortcut, or a terminal where you did not set the variable, it does not write a log.

To start it again from the same terminal without the log:

PowerShell:

```powershell
Remove-Item Env:RUSTICDL_DIAG
& "<path>\rusticdl.exe"
```

Command Prompt (`cmd.exe`):

```bat
set "RUSTICDL_DIAG="
"<path>\rusticdl.exe"
```

A shown speed of `0`, or a time remaining of `0`, is the em dash the window shows when it has no rate yet.

On Linux the same switch writes under `$XDG_STATE_HOME/RusticDL/diag`, or `~/.local/state/RusticDL/diag` when that variable is not set.
