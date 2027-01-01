# Native carried tools

Newt ships a private `tools/brush` on Linux x86-64 and macOS arm64, and
`tools/brush.exe` on Windows x86-64. It runs scripts and pipelines natively.
It needs no VM, WSL, Bash installation or change to the host shell.

From an unpacked release on Linux or macOS, try

```sh
./tools/brush -c 'printf "%s\n" beta alpha | sort | head -1'
./tools/brush -- "my script.sh" "two words"
```

In PowerShell, use

```powershell
.\tools\brush.exe -c 'printf "%s\n" beta alpha | sort | head -1'
.\tools\brush.exe -- "my script.sh" "two words"
```

The first command prints `alpha`. The second runs your script with one argument.
Use `-c 'commands' [name [args...]]` to set `$0` and the positional arguments.
Prefix a script name that starts with a dash with `--`.

Before either form you can use bash's `-e`, `-f`, `-u`, `-v` and `-x`, alone or
combined, and `-o` with `errexit`, `noglob`, `nounset`, `verbose`, `xtrace` or
`pipefail`, as in `-euo pipefail -c 'commands'`. `-l`, `--login`, `--noprofile`
and `--norc` are accepted and change nothing, because no login or startup file
is ever read. `--version` names Brush and newt's version.

Brush searches its own tools first and exports that search path to child
commands. Inside Brush, `bash` takes the same arguments. `bash script.sh` and
`bash -c 'commands'` start fresh Brush state with the caller's directory,
exported variables and redirections. An `exit` ends that invocation.
Unsupported flags and nesting beyond eight calls return 2. Interactive Bash,
automatic shebang substitution and full GNU compatibility are outside this
command's scope.

Running this executable directly uses **your account's permissions**. For
a confined Newt session on Linux or macOS, Agent Bridle runs `bash script.sh`
and `bash -c 'commands'`, without these options, in its own worker. File and
command grants still apply.
An explicit path like `/bin/bash` requests that external program. Confined
Windows sessions keep the restricted shell. See
[Windows ambient commands](../../docs/windows-ambient-shell.md).

## Find the executable

- In a release archive, look beside `newt`. Chocolatey keeps the same
  layout in the extracted package and creates no shims for private tools.
- In a deb or RPM, run `/usr/lib/newt-agent/tools/brush`.
- With Homebrew, run `"$(brew --prefix newt)/libexec/tools/brush"`.
- The npm CLI platform package contains `tools/` beside its native binary.
  The separate MCP npm package omits the pack.
- A Cargo build produces `newt-ambient-brush` and `newt-carried-tools`.
  Stage them as below to use the private command names and bundled utilities.

## Build and stage on Linux or macOS

Run from the workspace root. Use a fresh destination on the target platform.

```sh
cargo build --release --locked -p newt-agent -p newt-carried-tools
mkdir -p target/portable
cp target/release/newt target/portable/
./scripts/unix/install-carried-tools.sh \
  --binary target/release/newt-carried-tools \
  --brush target/release/newt-ambient-brush --newt-directory target/portable
./scripts/unix/test-carried-tools.sh --require-brush target/portable/tools
```

Pass `--ripgrep-archive <file>` for an offline install. The script also
supports manual staging on Intel macOS. On macOS Newt looks for the tools
beside the resolved executable. On Linux the standalone Brush command
selects the pack and Newt keeps its existing host search order.

## Build and stage on Windows

```powershell
cargo build --release --locked -p newt-agent -p newt-carried-tools
New-Item -ItemType Directory -Path target/portable
Copy-Item target/release/newt.exe target/portable/
./scripts/windows/Install-CarriedTools.ps1 `
  -BinaryPath target/release/newt-carried-tools.exe `
  -BrushPath target/release/newt-ambient-brush.exe -NewtDirectory target/portable
./scripts/windows/Test-CarriedTools.ps1 -ToolsDirectory target/portable/tools -RequireBrush
```

Both installers require a destination without a `tools` entry. They check
the pinned downloads and stage the complete directory before moving it into
place. On Windows, `-RipgrepArchive` and `-BusyboxArchive` accept local files
with the same checksums. The installer tries the BusyBox mirror only when
the upstream download fails. A checksum mismatch stops installation.

```text
tools/newt-carried-tools.exe
tools/{cat,head,tail,wc,ls,mkdir,rm,cp,mv,sort,uniq,tr,cut,echo,date,grep,which}.exe
tools/{sed,awk,xargs}.exe
tools/brush.exe
tools/newt-ambient-brush.exe
tools/rg.exe
tools/ripgrep-{COPYING,LICENSE-MIT,UNLICENSE}
tools/LICENSE-uutils
tools/LICENSE-busybox
tools/busybox-SOURCE.txt
```

The installer uses hardlinks where supported and copies otherwise. Archives
that expand links take more space. The multicall binary selects a utility by
executable name. `grep.exe` invokes the adjacent `rg.exe` by absolute path.
Only `sed`, `awk` and `xargs` have BusyBox names. The pack installs no
`bash.exe`, `sh.exe` or `busybox.exe` entry.

The 15 uutils crates use 0.12.0 (MIT). The Windows ripgrep
14.1.1 x86_64-pc-windows-msvc.zip pin is
`d0f534024c42afd6cb4d38907c25cd2b249b79bbe6cc1dbee8e3e37c2b6e25a1`.
The Unix installer pins the corresponding archive for each architecture.
Keep upstream notices, checksums and native tests together when updating them.

## Added commands (#2795)

BusyBox-w32 **FRP-6075-g169694ebd**, x64 Unicode build (Windows 10 1903+),
is pinned at `https://frippery.org/files/busybox/busybox-w64u-FRP-6075-g169694ebd.exe`
with SHA256 `6e263d154d8548d1eb936f65d1d8312c80df31c45974e48d6335e4dcc0f4f34c`.
The GPLv2 license is copied verbatim from that release's source tarball.
`busybox-SOURCE.txt` points to its corresponding source tarball on frippery.org.
Checksums are verified before copying executables into the completed pack;
corruption aborts installation and removes staging. Native tests cover renamed
hardlinks and independent copies, plus Brush pipelines and quoting for
`sed -n '2,3p'`, `sed -i 's/x/y/'`, `awk '{print $1}'`, `xargs -n1`, and `xargs -I{}`.
These are BusyBox applets, not a claim of full GNU utility compatibility.

`which [-a] [--] command ...` is implemented here with no additional dependency.
It searches PATH in order and, on Windows, PATHEXT in order (default
`.COM;.EXE;.BAT;.CMD` when unset). Explicit paths are checked directly;
recognized extensions are not appended twice. `-a` prints every distinct match;
by default only the first is printed. Exit 1 means at least one command was not
found; malformed options or no names exit 2. On Unix, matches must be regular
files with executable permission bits. On Windows, files must have a PATHEXT
extension. It reports paths, never executes the located commands.

## Bounded grep contract

Supported short flags (including clusters): `-r -R -E -F -P -n -c -v -i -l -w -o
-H -h -e PATTERN`. `-ePATTERN`, repeated `-e`, newline-separated patterns and
`--` work. Paths retain native OS encoding; patterns must be UTF-8. Unsupported
options and missing operands exit 2 with the supported set and a direct-rg hint.
No GNU long-option surface is claimed.

- `-r` recurses; `-R` additionally follows symlinks. Without either, directory
  operands are refused. No file operands means stdin, or `.` with recursion.
- Hidden and ignored files are searched. Input is treated as text, including
  binary input; GNU binary-file messages and locale collation are not provided.
- Default regex supports literals, `.`, `*`, anchors and simple bracket classes.
  `^` anchors only at pattern start and `$` only at pattern end; elsewhere
  they are literal. A leading `*`, including immediately after the initial
  `^`, is literal. Other `*` operators repeat the preceding atom; ambiguous
  repeated quantifiers (for example `a**`) are refused. Groups, including
  `\(*\)`, remain outside this subset and receive a supported-set refusal.
  ERE-only punctuation is escaped, so `alpha|beta` is literal in default mode.
  BRE escapes for groups, repetitions, word boundaries or backreferences and
  nested/POSIX bracket syntax are rejected. Use `-E` for rg's regex dialect
  (no backreferences/lookaround), `-F` for fixed strings, or `-P` for rg's PCRE2
  engine (`\K`, lookaround; the pattern is passed untranslated, #3151). `-P`
  needs an adjacent ripgrep built with PCRE2; if it is not, rg's own error is
  shown. `-E`, `-F` and `-P` conflict.
- `-c` counts matching lines, including printing `0` for a no-match file;
  no-match still exits 1. `-l` overrides count/only-matching in either order;
  count overrides only-matching. `-vo` suppresses output but completes the
  search to retain errors. `-n`, `-v`, `-i`, `-l`, `-w`, `-o`, `-H`, `-h`
  retain their usual meanings within this text/regex contract.
- rg configuration files, headings, automatic color and automatic line numbers
  are disabled. `-n` explicitly restores line numbers. Exit 0 is a match, 1 no
  match, 2 an argument/search/spawn error. stdout/stderr stream directly.

Portable tests protect argv semantics; the Windows CI package lane grounds them
with real installed executables, including the former silent `-rn` corruption,
`-E` encoding confusion, no-match counts, and command names with a spaced cwd.

Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 14:43 EST | Date: 2026-12-28
