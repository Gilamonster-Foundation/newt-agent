//! #3160: `shell_inspect` is a copy of agent-bridle-tool-shell's inspector, so newt-core
//! needs no confinement backend to read shell syntax. While bridle is a dependency the two must
//! agree on every input: the same inspection (compared as JSON), the same refusal, the same
//! literal word. The corpus is every string literal in the inherited tests, plus `extras`:
//! the boundary inputs and a few inputs those tests build at run time. Most inputs built at
//! run time are not compared: the timeout loops', the `DYNAMIC_DESCENDANT_WORDS` loops', and
//! the words the brace tests generate.

use crate::shell_inspect as ours;

const CORPUS: &[&str] = &[
    "echo '{1..2..99999999999999999999}'",
    r#"echo "{a..b..-9223372036854775808}""#,
    r"echo \{1..2..99999999999999999999}",
    "echo {1..2..9223372036854775807}",
    "echo {1..99999999999999999999}",
    "echo {x,y..99999999999999999999}",
    "echo {1..2..99999999999999999999",
    "echo {prefix..suffix..99999999999999999999}",
    "echo {1..2..1}",
    "echo {a..c..-9223372036854775808}",
    "echo {+1..-2..+9223372036854775808}",
    "echo text{a..b..1}{c..d..99999999999999999999}",
    "echo 猫; printf '%s' café",
    "printf 'café' | xargs wc -l",
    "printf 'λ🌱'; timeout 5 'cargo'  check",
    "printf '🌱'; cat <<'EOF'\ncafé\nEOF\n",
    r#"ls -1 $(find . -name "*.rs" -type f -exec wc -l {} + 2>/dev/null | sort -nr | head -10)"#,
    "env",
    "runtime-dependent program: {word}",
    "find . -exec {word} \\;",
    "{word}",
    "printf {word} literal",
    "-",
    "--",
    "-v",
    "--foreground",
    "-k",
    "--signal=TERM",
    "--unknown",
    "'-v'",
    r"\-v",
    r"\--",
    "'--'",
    r#""--""#,
    "timeout 5 {program} sh -c true",
    "incorrectly projected: {accepted:?}",
    "timeout -- 5 git status",
    "git",
    "-f",
    "-p",
    "-fp",
    "-sTERM",
    "-k1",
    "--sig=TERM",
    "--help",
    "--version",
    "timeout {options} 5 git status",
    "--preserve-status -v",
    "--signal=TERM --",
    "own process group",
    "{}",
    "outlive the tool's timeout or cancellation",
    "timeout '--foreground' 5 git status",
    "cannot independently intercept",
    "@(sh|env)",
    "+(sh)",
    "!(sh)",
    "?(sh)",
    "*(sh)",
    "{x}{printf,}",
    r"find . -exec {program} 5 sh -c true \;",
    "timeout 120",
    "'timeout' --foreground --preserve-status --verbose -s TERM -k 2s 0.5m",
    "/usr/bin/timeout --signal=9 --kill-after=1s -- 3h",
    "printf before; {prefix} 'cargo' check --offline 2>&1 | tail -30",
    "cargo",
    "'cargo'",
    "check",
    "--offline",
    "'cargo' check --offline",
    "timeout --unknown 2 cargo check",
    "timeout --help 2 cargo check",
    "timeout --version 2 cargo check",
    "timeout -s \"$SIGNAL\" 2 cargo check",
    "timeout $SECONDS cargo check",
    "timeout 2 \"$PROGRAM\" check",
    "timeout 2 sh -c 'cargo check'",
    "timeout 2 timeout 3 cargo check",
    "timeout NaN cargo check",
    "timeout -1 cargo check",
    "timeout 2",
    "{source}",
    "timeout 2 find . -exec git commit -m message \\;",
    "find",
    "timeout 2 cargo check --package \"$(printf package)\"",
    "find . -exec timeout 2 git commit -m delegated \\;",
    "timeout 3 find . -exec timeout 2 git commit -m delegated \\;",
    "git commit -m direct; find . -exec timeout 2 git commit -m delegated \\;",
    "--foreground --preserve-status -v --signal TERM --kill-after 0.25s -- 0",
    "-s 9 -k 0.1m 1d",
    "--signal=KILL --kill-after=2h 1e2s",
    "-- .5m",
    "+1E-2s",
    "1.d",
    "timeout {options} git status --short",
    "-s",
    "--signal",
    "--kill-after",
    "-- 2",
    "--signal= 2 git",
    "-s 'TERM!' 2 git",
    "--kill-after= 2 git",
    "-k -1 2 git",
    "-k NaN 2 git",
    "-k inf 2 git",
    "--kill-after=1e999 2 git",
    "-k \"$SECONDS\" 2 git",
    "-s $(printf TERM) 2 git",
    "-sTERM 2 git",
    "--unknown=2 2 git",
    "inf git",
    "1e999 git",
    "-0.1 git",
    "1ms git",
    "1d2h git",
    "0x1p0 git",
    "1_0 git",
    "'' git",
    "2 ''",
    "2 env git status",
    "2 /usr/bin/timeout 1 git status",
    "timeout {tail}",
    "{tail}",
    r"C:/Tools/TIMEOUT.EXE 2 find . -execdir 'git' status {} +",
    "C:/Tools/TIMEOUT.EXE",
    "-execdir 'git' status {} +",
    r"find . -ok C:/Tools/TIMEOUT.EXE 2 git status \;",
    r"timeout 2 find . -okdir timeout 1 git status \;",
    "literal $(touch never) `touch neither` 'unmatched\n",
    "cat <<'EOF'\n{body}EOF\n",
    "quoted heredoc inspection",
    "cat",
    "cat <<EOF\n'$(printf nested)' `printf backquoted`\nEOF\n",
    "expanding heredoc inspection",
    "printf",
    "{construct:?}",
    "git branch --show-current && git commit -m \"$(cat <<'EOF'\nsubject\n\nbody\nEOF\n)\" 2>&1 | tail -5",
    "compound heredoc inspection",
    "tail",
    "subject\n\nbody\n",
    "cat <<EOF\n$(if)\nEOF\n",
    "cat <<EOF\n$(printf -v target value)\nEOF\n",
    "cat <<EOF\n${value@P}\nEOF\n",
    "must retain nested refusal: {source}",
    "cat <<'EOF'\n$TOKEN\nEOF\n",
    "cat <<\"EOF\"\n$TOKEN\nEOF\n",
    "cat <<\\EOF\n$TOKEN\nEOF\n",
    "cat <<EOF\n$TOKEN\nEOF\n",
    "cat <<-EOF\n\t$TOKEN\n\tEOF\n",
    "{source:?}",
    "$TOKEN\n",
    "cat <<\"a'b\"\na'b\nprintf hidden\nab\n",
    "cat <<\"a\\b\"\na\\b\nprintf hidden\nab\n",
    "cat <<'a\\b'\na\\b\nprintf hidden\nab\n",
    "cat <<'a\"b'\na\"b\nprintf hidden\nab\n",
    "cat <<-\"a'b\"\n\ta'b\n\tprintf hidden\n\tab\n",
    "cat <<$'EOF'\nEOF\nprintf hidden\n$EOF\n",
    "cat <<$\"EOF\"\nEOF\nprintf hidden\n$EOF\n",
    "cat <<\"${EOF}\"\n${EOF}\nprintf hidden\nEOF\n",
    "cat <<'EOF'${x}\nEOF${x}\nprintf hidden\nx\n",
    "cat <<\"$((1))\"\n$((1))\nprintf hidden\n1\n",
    "cat <<${EOF}\n${EOF}\nprintf hidden\nEOF\n",
    "cat <<\"$(EOF)\"\n$(EOF)\nprintf hidden\nEOF\n",
    "cat <<${x:-\"y\"}\n$(printf hidden)\nx:-y\n",
    "cat <<\r'EOF'\n\rEOF\nprintf hidden\nEOF\n",
    "cat <<\x0c'EOF'\n\x0cEOF\nprintf hidden\nEOF\n",
    "cat <<-\r'EOF'\n\rEOF\nprintf hidden\nEOF\n",
    "cat <<\rEOF\n\rEOF\nprintf hidden\nEOF\n",
    "cat <<\"${<<'EOF' }\"\n${<<'EOF' }\nprintf hidden\nEOF\n",
    "cat <<\"${<<'EOF' ; echo }\"\n${<<'EOF' ; echo }\nprintf hidden\nEOF\n",
    "cat <<\"${<<'EOF' |echo }\"\n${<<'EOF' |echo }\nprintf hidden\nEOF\n",
    "cat <<\"$(<<'EOF')\"\n$(<<'EOF')\nprintf hidden\nEOF\n",
    "echo $(cat <<'EOF')\nprintf hidden\nEOF\n",
    "echo `echo 😀 é$(cat <<'EOF')\nprintf hidden\nEOF\n`",
    "x=\"${<<'EOF' }\" cat\n${<<'EOF' }\nprintf hidden\nEOF\n",
    "cat <<\"${<<'EOF' ; for }\"\n${<<'EOF' ; for }\nprintf hidden; cat <<'Z'\nEOF\ndo true; done\nZ\n",
    "cat <<\"${<<'EOF' ; y=( }\"\n${<<'EOF' ; y=( }\nprintf hidden; cat <<'Z'\nEOF\n)\nZ\n",
    "is not a plain word, the only delimiter the inspector accepts",
    "{source:?}: {error}",
    "cat <<EOF\nbody\nEOF\n",
    "cat << 'EOF'\nbody\nEOF\n",
    "cat <<\t\"EOF\"\nbody\nEOF\n",
    "cat <<\\EOF\nbody\nEOF\n",
    "cat <<-END_2.x-y\n\tbody\n\tEND_2.x-y\n",
    "cat 3<<EOF\nbody\nEOF\n",
    "cat <<EOF;\nbody\nEOF\n",
    "EOF",
    "EOX",
    "EO",
    r"`\r'EOF'`",
    "cat <<E\\\nOF\nbody\nEOF\n",
    r"`E\\nOF`",
    "cat <<\"${<<'EOF' \r}\"\n${<<'EOF' \r}\nprintf hidden\nEOF\n",
    r#"`"${<<'EOF' \r}"`"#,
    r#"`"a'b"`"#,
    "cat <<\"a\u{202e}b\"\nbody\na\u{202e}b\n",
    r#"`"a\u{202e}b"`"#,
    "{error:?}",
    "\"$x\u{202e}\n\" a",
    "dynamic name",
    r#"`"$x\u{202e}\n"`"#,
    "echo \"$(\nprintf '\u{202e}'\n)\"",
    r"`$(\nprintf '\u{202e}'\n)`",
    "{warnings:?}",
    "timeout 5 'git\u{202e}\n' status",
    r"`git\u{202e}\n`",
    "{reason:?}",
    "{text:?}",
    "but Brush reads it as a token of its own",
    "lies outside every token Brush reads",
    "cat <<EOF; echo \"$(printf hidden)\"\nbody\nEOF\n",
    "cat <<'EOF' && echo $(printf hidden)\nbody\nEOF\n",
    "cat <<EOF >\"$(printf hidden)\"\nbody\nEOF\n",
    "cat <<EOF $((1))\nbody\nEOF\n",
    "cat <<EOF $(true\nprintf hidden\nEOF\n)\n",
    "echo $(cat <<EOF; echo \"$(printf hidden)\"\nbody\nEOF\n)\n",
    "x=$(cat <<EOF $(true\nprintf hidden\nEOF\n)\nbody\nEOF\n)\n",
    "echo \"$(cat <<EOF $(true\nprintf hidden\nEOF\n)\nbody\nEOF\n)\"\n",
    "echo `cat <<EOF $(printf hidden)\nbody\nEOF\n`\n",
    "cat <<X\n$(cat <<EOF $(printf hidden)\nbody\nEOF\n)\nX\n",
    "cat <<X\n$(printf hidden <<EOF $(\ntrue\n)\nbody\nEOF\n)\nX\n",
    "Brush reads a `$(` as text",
    "echo $(printf a) && cat <<EOF\nbody\nEOF\n",
    "cat <<EOF\nbody\nEOF\necho $(printf a)\n",
    "git commit -m \"$(cat <<'EOF'\nsubject\n\nbody\nEOF\n)\"\n",
    "cat <<'EOF'\ndon't run $(this)\nEOF\n",
    "x=$(\n  echo a # c\n  echo b\n)\n",
    "echo a # c",
    "echo a \\\n b\n",
    "cat <<EOF\n`printf open\nEOF\n",
    "cat <<EOF\n$\\\n(printf ran)\nEOF\n",
    "cannot inspect expanding here-document",
    "cat <<'EOF'\n`printf open\nEOF\n",
    "cat <<'EOF'\n$\\\n(printf ran)\nEOF\n",
    "inspection",
    "ls",
    "-1",
    r#"$(find . -name "*.rs" -type f -exec wc -l {} + 2>/dev/null | sort -nr | head -10)"#,
    "inner inspection",
    r#"find . -name "*.rs" -type f -exec wc -l {} + 2>/dev/null"#,
    "sort -nr",
    "head -10",
    "/dev/null",
    "wc",
    "-l",
    "-exec wc -l {} +",
    "find -exec",
    r#"echo "$(printf '%s' "$(uname)")" $(pwd)"#,
    "first inner",
    "$(uname)",
    r#"for f in $(find . -name '*.rs' -type f); do wc -l "$f"; done"#,
    "find substitution",
    r#"wc -l "$f""#,
    "flattened control-flow projection",
    r#"for f in $(find . -name '*.rs' -type f -not -path '*/target/*' -not -path '*/.git/*'); do wc -l "$f"; done | sort -nr | head -10"#,
    r#"find . -name '*.rs' -type f -not -path '*/target/*' -not -path '*/.git/*'"#,
    ".",
    "-name",
    "-type",
    "f",
    "-not",
    "-path",
    "'*/target/*'",
    "'*/.git/*'",
    "sort",
    "head",
    r#"echo "$((1 + 2))" `pwd`"#,
    r#"echo "$((1 + 2 * (3 - 4)))" "$((1 ? 2 : 3))" "$((16#ff & 7))" "$[4 + 5]""#,
    "static arithmetic inspection",
    "1 + 2 * (3 - 4)",
    "1 ? 2 : 3",
    "16#ff & 7",
    "4 + 5",
    "echo $((counter))",
    "echo $[counter]",
    "echo $((array[index]))",
    "echo $((counter += 1))",
    "echo $((++counter))",
    "counter=2; echo $((counter + 1))",
    r#"payload='array[$(printf SHOULD_NOT_RUN >&2)0]'; echo "$((payload))""#,
    r#"index='$(printf SHOULD_NOT_RUN >&2)'; echo "$((array[index]))""#,
    "runtime-state arithmetic must fail closed",
    "runtime shell state",
    "unexpected refusal for `{source}`: {error}",
    "echo $(( $counter + 1 ))",
    "echo $(( ${counter} + 1 ))",
    "echo $(( $(printf 1) + 1 ))",
    "echo $(( `printf 1` + 1 ))",
    "echo $((1 + $((2))))",
    "nested expansion must fail closed: {source}",
    r#"echo "${array[1 + 2]}" "${value:1 + 2:3}""#,
    "state-free parameter arithmetic",
    r#"echo "${array[index]}""#,
    "parameter array subscript depends on runtime shell state",
    r#"echo "${value:offset:2}""#,
    "parameter substring offset depends on runtime shell state",
    r#"echo "${value:1:length}""#,
    "parameter substring length depends on runtime shell state",
    r#"payload='$(printf SHOULD_NOT_RUN >&2)'; echo "${payload@P}""#,
    "prompt-expanding parameter transformation",
    r#"ref='array[$(printf SHOULD_NOT_RUN >&2)0]'; echo "${!ref}""#,
    "indirect parameter expansion",
    "runtime-derived parameter evaluation must fail closed",
    "subscript in an assignment",
    "not refused for its index: {approved:#?}\nrefused: {refused:#?}",
    "payload='$(touch M)'; a['{$,}{payload@P}']=1",
    r#"payload='$(touch M)'; a["{\$,}{payload@P}"]=1"#,
    "x='{$,}(touch M)'; a[$x]=1",
    "a['$(touch M)']=1",
    "a['$(touch M)']=1 true",
    "a['$(touch M)']+=1",
    "x='$(touch M)'; a[$x]=1",
    "a[~0]=1",
    "a[~+0]=1",
    "a[~-0]=1",
    "a[~0/1]=1",
    "a[1+~0]=1",
    "a[i]=1",
    "a[0]=1",
    "a[1+2*3]=x",
    "a[0]+=$x",
    "declare a[$i]=1",
    "typeset a[$i]=1",
    "local a[$i]=1",
    "readonly a[$i]=1",
    "export a[$i]=1",
    "declare a[~0]=1",
    r"\declare a[$i]=1",
    "declare 'a[$(touch M)]=1'",
    "declare a[2]=b",
    "declare 'a[2]=b'",
    "echo a[i]=1",
    "http POST example.org/users user[name]=bob",
    "curl -d user[name]=bob -d user[email]=b@example.org https://example.org/u",
    "shopt -s expand_aliases; alias e=; e a['$(touch M)']=1",
    "shopt -s expand_aliases; alias e='touch M'; e",
    "shopt -s expand_aliases; alias echo=; echo a['$(touch M)']=1",
    "`alias` cannot be projected statically",
    "not refused for `alias`: {approved:#?}",
    "echo ${unset:-${payload@P}}",
    "prompt-expanding",
    r#"echo "${unset:-${payload@P}}""#,
    "echo ${unset:=${payload@P}}",
    "echo ${unset:?${payload@P}}",
    "echo ${set:+${payload@P}}",
    "echo ${value#${pattern@P}}",
    "echo ${value##${pattern@P}}",
    "echo ${value%${pattern@P}}",
    "echo ${value%%${pattern@P}}",
    "echo ${value^${pattern@P}}",
    "echo ${value^^${pattern@P}}",
    "echo ${value,${pattern@P}}",
    "echo ${value,,${pattern@P}}",
    "echo ${unset:-$[z=5]}",
    "arithmetic nested inside parameter",
    "echo ${unset:-$[y]}",
    "echo ${value/${pattern@P}/x}",
    "echo ${value/x/${replacement@P}}",
    "echo ${unset:-${outer:-${payload@P}}}",
    "echo ${unset:-${!reference}}",
    "echo ${unset:-${array[index]}}",
    r#"echo "${unset:-'${payload@P}'}""#,
    "echo ${unset:-'${payload@P}'}",
    "cat <<EOF\n${unset:-${payload@P}}\nEOF\n",
    "an expansion nested in a parameter operand must fail closed",
    "echo ${unset:-default}",
    r#"echo "${XDG_CONFIG_HOME:-$HOME/.config}""#,
    "echo ${value/x/y} ${value#*.}",
    "echo ${unset:-${set:-plain}}",
    "cat <<'EOF'\n${unset:-${payload@P}}\nEOF\n",
    "`{source}`: {error}",
    "echo {}x{}",
    "${a:-",
    "}",
    "unbounded operand nesting",
    "nests too deeply",
    "{error}",
    "{}0{}",
    "${a[",
    "]}",
    "echo ${{u:-'{}'}}",
    "${a-",
    r#"${a-"}""#,
    "cat <<EOF\n{}\nEOF\n",
    "cat <<EOF\nit's {}\nEOF\n",
    "echo {subscripts}",
    "a[{subscripts}]=1",
    "echo $(( {}0 ))",
    "a[",
    "{}}}",
    "{a,",
    "$(",
    "echo $(({}1{}))",
    "(",
    ")",
    "echo \"$( {}echo x{} )\"",
    "( ",
    " )",
    "echo ${{x:{}1{}}}",
    "declare 'a[{}1{}]=1'",
    "deep nesting must fail closed",
    r#"dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)""#,
    r#"dir="$(cd "$(dirname "$(readlink -f "${BASH_SOURCE[0]}")")" && pwd)""#,
    r#"echo "$(basename "$(dirname "$(dirname "$(pwd)")")")""#,
    r#"echo "${a:-${b:-${c:-${d:-x}}}}""#,
    r#"echo "${x//[[:space:]]/_}""#,
    r#"curl -d '{"a":{"b":{"c":{"d":{"e":{"f":1}}}}}}' http://localhost/"#,
    "echo $(( (1 + 2) * (3 + 4) ))",
    "cat <<EOF\n{\n  \"a\": {\"b\": {\"c\": {\"d\": {\"e\": {\"f\": 1}}}}}\n}\nEOF\n",
    "echo '\\'$x{braces}",
    "echo '${{'$x{braces}",
    "echo ${{({braces}",
    r#"${x:-"${('"'}"}'"#,
    "hidden nesting must fail closed",
    "echo {}",
    r"${a:-'\'}",
    r#"echo "$((60 * 60))s: ${a[0]} ${a[1]}""#,
    "echo \"$(date '+%Y') ${{a[0]}}{}\"",
    " ${v}",
    "one read past the limit",
    "cat <<'EOF' > m.py\nmatrix[0] = [[[[1]]]]\nEOF\n",
    "cat <<'EOF'\nx[0] = [[[1, 2], [3, 4]], [[5, 6], [7, 8]]]\nEOF\n",
    "cat <<'EOF'\nx[[[0]]] = 1\nEOF\n",
    "cfg[0]='[[[1,2],[3,4]]]'",
    r#"kubectl patch deployment web -p '{"spec":{"template":{"spec":{"containers":[{"name":"web","resources":{"limits":{"memory":"1Gi"}}}]}}}}'"#,
    "jq '{a:{b:{c:{d:{e:{f:{g:1}}}}}}}' data.json",
    r#"p='{"a":{"b":{"c":{"d":{"e":{"f":{"g":1}}}}}}}'"#,
    r#"printf '{"a":{"b":{"c":{"d":{"e":{"f":{"g":"%s"}}}}}}}\n' v"#,
    "{source:?}: {e}",
    "\n",
    "echo $x{}b{}",
    "{}${{a[0]}}{}",
    "${x:-",
    "echo $x{{a,{}}}",
    "`{at_limit}`: {error}",
    "one level past the limit",
    "`{past_limit}`: {error}",
    "{}b{}",
    "a command name past the limit",
    "{1..2..99999999999999999999}",
    "{a..c..99999999999999999999}",
    "echo $x{1..2..99999999999999999999}",
    "a parser panic must fail closed",
    "panicked",
    "<<E$(($(( ))\nE\n)\n",
    "\"$(3<<EOF$(\t $[)])\n",
    "${x:-$(<<E)\nE\n",
    "a tokenizer panic must fail closed",
    "echo still-usable",
    "the parser stays usable after a panic",
    r#"printf -- λπ"$(echo café)""#,
    "$(echo café)",
    "echo café",
    "echo $(uname",
    "$PROGRAM --version",
    "find . -exec \"$PROGRAM\" {} +",
    r#"eval "$(generate-script)""#,
    r#"source "$(choose-file)""#,
    r#"builtin eval "$(generate-script)""#,
    r#"command source "$(choose-file)""#,
    r#"command find . -exec rm {} +"#,
    r#"env MODE=test sh -c "run-hidden-command""#,
    r#"xargs rm"#,
    r#"/usr/bin/env python3 -c "run_hidden_command()""#,
    r#"/opt/tools/python3.12 -c "run_hidden_command()""#,
    "a dispatcher or interpreter must not bypass inspection",
    "cannot be projected statically",
    r#"trap 'run-hidden-command' EXIT"#,
    "fc -s",
    "a deferred evaluator must not be projected",
    r#"printf -v result '%s' value"#,
    r#"printf -vresult '%s' value"#,
    r#"printf '-v' result '%s' value"#,
    "Brush printf -v must not reparse a target",
    "`printf -v`",
    "reparses its assignment target",
    r#"option=-v; printf "$option" result '%s' value"#,
    "a dynamic first argument could select -v",
    "dynamic first argument",
    "could select `-v`",
    "unexpected dynamic-option refusal: {dynamic}",
    r#"printf -- -v literal"#,
    "`--` makes -v the literal format operand",
    r#"printf '%s' -v literal"#,
    "arguments after the format operand cannot select -v",
    "python.exe",
    "python",
    "PowerShell.EXE",
    "powershell",
    "pwsh.exe",
    "pwsh",
    "find.exe",
    "cmd.exe",
    "cmd",
    "python.COM",
    "python.BAT",
    "python.CMD",
    "unexpected classification for {program}",
    r#"C:/Tools/PYTHON.EXE -c "run_hidden_command()""#,
    r#"C:/Tools/PowerShell.ExE -Command "run-hidden-command""#,
    r#"C:/Tools/PwSh.ExE -Command "run-hidden-command""#,
    r#"C:/Windows/System32/CmD.ExE /C "run-hidden-command""#,
    "a Windows-spelled interpreter must fail closed",
    r#"C:/Windows/System32/FIND.EXE . -exec WC.EXE -l {} +"#,
    "Windows-spelled find inspection",
    "C:/Windows/System32/FIND.EXE",
    "WC.EXE",
    "-exec WC.EXE -l {} +",
    "printf a | head -1 && printf b &",
    "flattened inspection",
    "pipeline topology",
    "conditional relationship",
    "background lifecycle",
    r#"find . -exec printf '[%s]\n' + {} \;"#,
    "[%s]\\n",
    "+",
    "a literal plus argument must not truncate the disclosed child argv",
    "agent-bridle-shell-inspect-no-exec-{}-{suffix}",
    "echo $(touch '{}')",
    "inspection executed the substitution",
    "printf ok",
    "serialize",
    "source",
    "schema_version",
    "commands",
    "program",
    "argv",
    "redirects",
    "descendant_execs",
    "constructs",
    "warnings",
    "payload='$(touch M)'; echo ${{payload@P,y}}",
    "payload='$(touch M)'; echo ${payload{@P,}}",
    r#"echo "${unset:-"${(,x}touch M){}"}""#,
    r#"echo "${unset:-x"${(,y}touch M){}"}""#,
    "payload='$(touch M)'; echo hi > /dev/null${{payload@P,y}}",
    "payload='$(touch M)'; echo {$,}{payload@P}",
    "payload='$(touch M)'; for v in {$,}{payload@P}; do :; done",
    "payload='$(touch M)'; a=(${{payload@P,y}})",
    "payload='$(touch M)'; a[{$,}{payload@P}]=1",
    "payload='$(touch M)'; echo x={$,}{payload@P}",
    r#"echo "${unset:-"{$,}(touch M; printf ran)"}""#,
    "echo ${x%?{${a[,}{:(]?,]}%}@~",
    "brace reassembly must fail closed",
    "brace expansion",
    r#"payload='$(touch M)'; x=${{payload@P,y}}; echo "$x""#,
    "payload='$(touch M)'; read -r v <<< {$,}{payload@P}",
    "out=${TMPDIR:-/tmp}/x.{log,err}",
    r#"x="${unset:-"{$,}(touch M)"}""#,
    "cat <<EOF\n${unset:-\"{$,}(touch M)\"}\nEOF\n",
    r#""$dir"/{a,b}"#,
    r#""$f"{,.bak}"#,
    "$HOME/{a,b}",
    "${HOME}/{a,b}",
    "$x{a,b}",
    r"{a,b}$'\n'",
    r#""$v".{a,b}"#,
    "src/{lib,main}.rs",
    "file{1..3}.txt",
    "echo {word}",
    "`{word}`: {error}",
    r#"mv "${file%.*}".{txt,md}"#,
    r#"echo "${XDG_CONFIG_HOME:-$HOME/.config}"/app/{a,b}"#,
    r#"cp -r "$(git rev-parse --show-toplevel)"/{a,b} /tmp/x"#,
    "a runtime value beside braces",
    "assign the",
    "one million words; about 40 seconds in a debug build",
    "$",
    "{",
    ",",
    "]",
    "@P",
    "x",
    "y",
    "\"",
    "'",
    "`",
    "\\",
    "!",
    ":",
    "..",
    "1",
    "2",
    " ",
    "#",
    "%",
    "/",
    "=",
    "?",
    "~",
    "${",
    "$[",
    "$((",
    "))",
    ":-",
    "a",
    "$'",
    "$\"",
    "${x}",
    "$x",
    "${x%",
    "${x/",
    "${!",
    "@",
    "${x:",
    ":(",
    "^",
    "<(",
    ">(",
    "{}{{{},{}}}{}",
    "{}{{{},{}}}{}{{{},{}}}{}",
    "echo",
    "{word:?} -> {result:?}: {novel:?}",
    "brace fuzz: seed {SEED:#x}, {ITERATIONS} words, {one_word} admitted as one word, \
         {admitted} with a brace expression ({process_tokens} holding `<(` or `>(`), \
         {checked} results reparsed, {} bypasses",
    "{current:0width$}",
    "{prefix}{option}",
];

const WORDS: &[(&str, Option<&str>)] = &[
    ("/usr/bin/@(env)", None),
    ("/usr/bin/@(timeout)", None),
    ("@(a|b)", None),
    ("+(x)", None),
    ("!(x)", None),
    ("?(x)", None),
    ("*(x)", None),
    ("a@(b)", None),
    ("!()", None),
    ("{a}{b,c}", None),
    ("{}{1..2}", None),
    ("'{a}'{b,c}", None),
    ("x{a}{,}", None),
    ("{a}{b,c}{d}", None),
    ("a=(b c)", None),
    ("*", None),
    ("x.*", None),
    ("[", None),
    ("{a,b}", None),
    ("{1..2}", None),
    ("literal", Some("literal")),
    ("owner/r", Some("owner/r")),
    ("done", Some("done")),
    ("a=~/x", Some("a=~/x")),
    ("{a}b{c}", Some("{a}b{c}")),
    ("''", Some("")),
    ("'two words'", Some("two words")),
    ("'!(x)'", Some("!(x)")),
    (r#""@(a|b)""#, Some("@(a|b)")),
    (r"a\(b", Some("a(b")),
    (r"@\(a\|b\)", Some("@(a|b)")),
    ("'a=(b c)'", Some("a=(b c)")),
    (r"a=\(b\ c\)", Some("a=(b c)")),
    ("'*.rs'", Some("*.rs")),
    ("résumé", Some("résumé")),
];

const REFUSED_TIMEOUTS: &[&str] = &[
    "timeout 5 - git status",
    "timeout 5 -- git status",
    "timeout 5 -v git status",
    "timeout 5 --foreground git status",
    "timeout 5 -k git status",
    "timeout 5 --signal=TERM git status",
    "timeout 5 --unknown git status",
    "timeout 5 '-v' git status",
    r"timeout 5 \-v git status",
    r"timeout 5 \-- git status",
    "timeout 5 '--' git status",
    r#"timeout 5 "--" git status"#,
    "timeout -f 5 git status",
    "timeout -p 5 git status",
    "timeout -fp 5 git status",
    "timeout -sTERM 5 git status",
    "timeout -k1 5 git status",
    "timeout --sig=TERM 5 git status",
    "timeout --help 5 git status",
    "timeout --version 5 git status",
];

fn extras() -> Vec<String> {
    let mut inputs: Vec<String> = ["", " ", "\n", "\0", "é ü $(echo é)"]
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    // The size limit exactly, and one byte over it.
    inputs.push("a".repeat(ours::MAX_SOURCE_BYTES));
    inputs.push("a".repeat(ours::MAX_SOURCE_BYTES + 1));
    // Nesting deeper than the depth limit.
    inputs.push(format!("{}x{}", "$(".repeat(40), ")".repeat(40)));
    for prefix in [
        "timeout 120",
        "'timeout' --foreground --preserve-status --verbose -s TERM -k 2s 0.5m",
        "/usr/bin/timeout --signal=9 --kill-after=1s -- 3h",
    ] {
        inputs.push(format!(
            "printf before; {prefix} 'cargo' check --offline 2>&1 | tail -30"
        ));
    }
    // The inherited tests build two more inputs at run time, so the literals in `CORPUS`
    // are their parts and not what the inspector is given: a quoted heredoc whose body
    // holds a substitution, a backquote and an unmatched quote, and a substitution around
    // a quoted path.
    let body = "literal $(touch never) `touch neither` 'unmatched\n";
    inputs.push(format!("cat <<'EOF'\n{body}EOF\n"));
    inputs.push("echo $(touch '/tmp/newt-inspect-marker')".to_string());
    // The nesting bounds' inputs (#557): each limit, and one step past it.
    let subscripts = format!("{}0{}", "${a[".repeat(5), "]}".repeat(5));
    let braces = format!("{}}}", "{a,".repeat(13));
    let reads = |n: usize| format!("echo \"$(date '+%Y') ${{a[0]}}{}\"", " ${v}".repeat(n));
    let brace_words = |n: usize| format!("echo $x{}b{}", "{a,".repeat(n), "}".repeat(n));
    let operands = |n: usize| format!("{}${{a[0]}}{}", "${x:-".repeat(n), "}".repeat(n));
    inputs.extend([
        format!("echo {}x{}", "${a:-".repeat(40), "}".repeat(40)),
        format!("echo ${{u:-'{}'}}", "${a-".repeat(20)),
        format!("echo ${{u:-'{}'}}", r#"${a-"}""#.repeat(18)),
        format!("cat <<EOF\n{}\nEOF\n", "${a-".repeat(20)),
        format!("cat <<EOF\nit's {}\nEOF\n", "${a-".repeat(20)),
        format!("echo {subscripts}"),
        format!("a[{subscripts}]=1"),
        format!("echo $(( {}0 ))", "a[".repeat(5)),
        format!("cat <<EOF\n{}\nEOF\n", "$(".repeat(11)),
        format!("echo $(({}1{}))", "(".repeat(10), ")".repeat(10)),
        format!("echo \"$( {}echo x{} )\"", "( ".repeat(10), " )".repeat(10)),
        format!("echo ${{x:{}1{}}}", "(".repeat(10), ")".repeat(10)),
        format!("declare 'a[{}1{}]=1'", "(".repeat(10), ")".repeat(10)),
        format!("echo '\\'$x{braces}"),
        format!("echo '${{'$x{braces}"),
        format!("echo ${{({braces}"),
        braces,
        format!("cat <<EOF\n{}\nEOF\n", r#"${x:-"${('"'}"}'"#.repeat(16)),
        format!("echo {}", r"${a:-'\'}".repeat(11)),
        reads(4),
        reads(5),
        brace_words(6),
        brace_words(7),
        format!("echo {}", operands(5)),
        format!("echo $x{{a,{}}}", operands(4)),
        format!("{}b{}", "{a,".repeat(7), "}".repeat(7)),
    ]);
    // One input per construct the inspector refuses, so the parity corpus reaches
    // every refusal arm in `shell_inspect::collect_pipeline_nodes` and the guard
    // test below can pin each arm to its corpus coverage.
    for source in [
        "if true; then echo a; fi",
        "while false; do echo a; done",
        "until true; do echo a; done",
        "case a in b) echo b;; esac",
        "( echo a )",
        "{ echo a; }",
        "[[ -n x ]]",
        "for f in a b; do echo \"$f\"; done > out.txt",
        "f() { echo a; }",
    ] {
        inputs.push(source.to_string());
    }
    inputs.extend(REFUSED_TIMEOUTS.iter().map(|s| (*s).to_string()));
    inputs.push("timeout -- 5 git status".to_string());
    for (word, _) in WORDS {
        inputs.extend([
            (*word).to_string(),
            format!("timeout 5 {word} status"),
            format!("printf {word} literal"),
            format!("find . -exec {word} \\;"),
            format!("find . -exec word-probe {word} \\;"),
        ]);
    }
    inputs
}

#[test]
fn the_copy_inspects_every_input_as_bridle_does() {
    let inputs: Vec<String> = CORPUS
        .iter()
        .map(|s| (*s).to_string())
        .chain(extras())
        .collect();
    let (mut accepted, mut refused) = (0, 0);
    for input in &inputs {
        let (a, b) = (
            ours::inspect_shell(input),
            agent_bridle::inspect_shell(input),
        );
        match (&a, &b) {
            (Ok(a), Ok(b)) => {
                assert_eq!(
                    serde_json::to_value(a).unwrap(),
                    serde_json::to_value(b).unwrap(),
                    "{input:?}"
                );
                accepted += 1;
            }
            (Err(a), Err(b)) => {
                assert_eq!(format!("{a:?}"), format!("{b:?}"), "{input:?}");
                refused += 1;
            }
            _ => {
                panic!("one inspector accepted {input:?} and the other refused it: {a:?} vs {b:?}")
            }
        }
        assert_eq!(
            ours::literal_shell_word(input).map_err(|e| format!("{e:?}")),
            agent_bridle_tool_shell::literal_shell_word(input).map_err(|e| format!("{e:?}")),
            "{input:?}"
        );
    }
    // Anti-vacuous: the corpus reaches both outcomes in numbers.
    assert!(
        accepted > 50 && refused > 20,
        "accepted {accepted}, refused {refused} of {}",
        inputs.len()
    );
}

/// Every refusal arm in `shell_inspect::collect_pipeline_nodes` must have at
/// least one corpus input (over `CORPUS` plus `extras()`) on which both
/// inspectors refuse with the identical error text. This is a drift guard in
/// two directions: removing an input drops its arm's coverage, and bridle's
/// inspector beginning to represent a construct (e.g. an `if`) leaves that arm
/// with no refusing input even though the copy is still byte-identical.
#[test]
fn every_refusal_arm_has_a_corpus_input() {
    // (construct refused, the exact error message its arm produces)
    const REFUSALS: &[(&str, &str)] = &[
        (
            "redirections on a for loop",
            "redirections on a for loop are not yet represented by the stable inspection projection",
        ),
        (
            "extended test `[[ ]]`",
            "extended test commands are not yet represented by the stable inspection projection",
        ),
        (
            "compound command (if/while/until/case/subshell/brace group)",
            "compound shell commands are not yet represented by the stable inspection projection",
        ),
        (
            "shell function definition",
            "shell function definitions are not yet represented by the stable inspection projection",
        ),
    ];

    let inputs: Vec<String> = CORPUS
        .iter()
        .map(|s| (*s).to_string())
        .chain(extras())
        .collect();

    for (construct, message) in REFUSALS {
        let covered = inputs.iter().any(|input| {
            matches!(
                ours::inspect_shell(input),
                Err(ref error) if error.message() == *message
            ) && matches!(
                agent_bridle::inspect_shell(input),
                Err(ref error) if error.message() == *message
            )
        });
        assert!(
            covered,
            "refusal arm for {construct:?} (`{message}`) has no corpus input"
        );
    }
}

#[test]
fn timeout_and_find_descendants_have_explicit_refusal_expectations() {
    let sources = REFUSED_TIMEOUTS.iter().map(|s| (*s).to_string()).chain(
        WORDS
            .iter()
            .filter(|(_, expected)| expected.is_none())
            .flat_map(|(word, _)| {
                [
                    format!("timeout 5 {word} status"),
                    format!(r"find . -exec {word} \;"),
                ]
            }),
    );
    for source in sources {
        assert!(ours::inspect_shell(&source).is_err(), "newt: {source}");
        assert!(
            agent_bridle::inspect_shell(&source).is_err(),
            "bridle: {source}"
        );
    }
    let source = "timeout -- 5 git status";
    assert_eq!(
        ours::inspect_shell(source).unwrap().commands[0].descendant_execs[0].program,
        "git"
    );
    assert_eq!(
        agent_bridle::inspect_shell(source).unwrap().commands[0].descendant_execs[0].program,
        "git"
    );
}

#[test]
fn static_word_corpus_has_explicit_runtime_expectations() {
    for &(word, expected) in WORDS {
        assert_eq!(
            ours::literal_shell_word(word).ok().as_deref(),
            expected,
            "{word}"
        );
        assert_eq!(
            agent_bridle_tool_shell::literal_shell_word(word)
                .ok()
                .as_deref(),
            expected,
            "{word}"
        );
        let find = format!("find . -exec word-probe {word} \\;");
        match expected {
            Some(value) => {
                assert_eq!(
                    ours::inspect_shell(&find).unwrap().commands[0].descendant_execs[0].argv[1],
                    value
                );
                assert!(
                    ours::inspect_shell(&format!("printf {word} literal")).is_ok(),
                    "{word}"
                );
            }
            None => {
                assert!(ours::inspect_shell(&find).is_err(), "{word}");
                assert!(
                    ours::inspect_shell(&format!("printf {word} literal")).is_err(),
                    "{word}"
                );
                assert!(
                    ours::inspect_shell(&format!("find . -exec {word} \\;")).is_err(),
                    "{word}"
                );
                assert!(
                    ours::inspect_shell(word).map_or(true, |inspection| inspection
                        .commands
                        .iter()
                        .all(|command| command.program.is_none())),
                    "{word}"
                );
            }
        }
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 10:35 EST | Date: 2026-12-27
