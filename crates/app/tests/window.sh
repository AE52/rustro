#!/bin/bash
# Opens the window on a screen of its own and uses it with the keyboard and the mouse:
#   xvfb-run -s "-screen 0 1280x800x24" crates/app/tests/window.sh <folder of the programs> <folder for pictures>
# Needs openbox, xdotool, xclip, imagemagick and a Vulkan driver, such as Mesa's for the processor.
set -u
bin=$(realpath "$1") out=$2
mkdir -p "$out" && out=$(realpath "$out")
dir=$(mktemp -d)
export RUSTRO_HOME=$dir/home SHELL=/bin/bash HOME=$dir PS1='$ '
bad=0
check() { if [ "$2" = yes ]; then echo "ok   $1"; else echo "BAD  $1"; bad=1; fi; }
picture() { sleep 1; import -window root "$out/$1.png"; }
# Waits until a command goes well.
until_ok() { for _ in $(seq 50); do if eval "$1" >/dev/null 2>&1; then echo yes; return; fi; sleep 0.2; done; echo no; }

git config --global user.name T && git config --global user.email t@example.com && git config --global init.defaultBranch main
git init -q "$dir/demo" && cd "$dir/demo" && printf 'one\ntwo\n' > notes.txt && git add -A && git commit -qm first
# Stand-ins: an agent that names its conversation and ends when it is told to, and a gh that opens nothing.
mkdir "$dir/bin"; echo "export PATH=$dir/bin:\$PATH" > "$dir/.bash_profile"; export PATH=$dir/bin:$PATH
cat > "$dir/bin/claude" <<END
#!/bin/bash
echo "started with: \${*: -2}"
echo '{"hook_event_name":"Stop","session_id":"conversation-7"}' | "$bin/rustro" hook
read -r _
END
cat > "$dir/bin/gh" <<END
#!/bin/bash
echo "\$@" > "$dir/gh-was-told"; echo https://example.com/pull/1
END
echo '#!/bin/bash' > "$dir/bin/xdg-open"; echo "echo \"\$1\" > $dir/opened" >> "$dir/bin/xdg-open"
chmod +x "$dir"/bin/*
openbox & "$bin/rustro" server 2>"$out/server.log" & sleep 1
"$bin/rustro" project add "$dir/demo" >/dev/null
"$bin/rustro" worktree new 1 login-page >/dev/null
s=$("$bin/rustro" start "$dir/demo" shell)
"$bin/rustro" send "$s" "clear; printf '\\033[31mred \\033[1;32mbold green\\033[0m \\033[7mturned\\033[0m \\033[4mline\\033[0m ğüşiöç ─┼─\\n'"
open_window() {
    "$bin/rustro-app" 2>>"$out/app.log" & app=$!
    check "the window opens" "$(until_ok 'xdotool search --onlyvisible --name Rustro')"
    w=$(xdotool search --onlyvisible --name Rustro | head -1)
    xdotool windowactivate --sync "$w" windowsize --sync "$w" 1180 740 windowmove "$w" 20 25
}
open_window
picture 1-open
at() { xdotool mousemove --window "$w" "$1" "$2"; sleep 0.2; }

at 700 400; xdotool click 1
xdotool type --delay 30 'echo typed-$((40+2))'; xdotool key Return
check "typing arrives" "$(until_ok "'$bin/rustro' show $s | grep -q typed-42")"
picture 2-typed

xdotool type --delay 30 'clear; echo choose-this'; xdotool key Return; sleep 1
at 310 57; xdotool click --repeat 2 --delay 60 1; xdotool key super+c
check "a word is chosen and copied" "$(until_ok 'xclip -o -selection clipboard | grep -q "choose\|this"')"
picture 3-chosen

xdotool type --delay 30 "clear; echo choose-more; printf '\\033[?1000h\\033[?1006h'; cat -v"; xdotool key Return; sleep 1
at 700 300; xdotool click 1; xdotool key Return
check "a program gets the mouse" "$(until_ok "'$bin/rustro' show $s | grep -q '\[<0;'")"
at 310 57; xdotool keydown shift; xdotool click --repeat 2 --delay 60 1; xdotool keyup shift; xdotool key super+c
check "shift chooses there, too" "$(until_ok 'xclip -o -selection clipboard | grep -q "choose-more"')"
xdotool key ctrl+c; xdotool type --delay 30 "printf '\\033[?1000l'; clear; seq 3000000; echo end-\$((50+5))"; xdotool key Return; sleep 0.5
xdotool mousemove --window "$w" 947 19 click 1; sleep 0.3; xdotool click 1
check "much output comes to its end" "$(until_ok "'$bin/rustro' show $s | grep -q end-55")"
picture 3b-much-output

echo three >> notes.txt; echo new > new.txt
git init -q --bare "$dir/far.git"; git remote add origin "$dir/far.git"
at 947 19; xdotool click 1; sleep 2.5
at 900 61; xdotool click 1; sleep 1
picture 4-changes
at 763 87; xdotool click 1 # leaves new.txt out
at 900 129; xdotool click 1; xdotool type --delay 30 'From the window'; picture 5-message; xdotool key Return
check "the chosen file is committed" "$(until_ok '[ "$(git show --format=%s --name-only | xargs)" = "From the window notes.txt" ]')"
check "the other one is left out" "$([ "$(git status --porcelain)" = "?? new.txt" ] && echo yes || echo no)"
sleep 2.5; picture 6-committed
at 835 134; xdotool click 1
check "the branch is pushed" "$(until_ok '[ "$(git -C $dir/far.git rev-parse main)" = "$(git rev-parse HEAD)" ]')"
picture 7-pushed
at 895 134; xdotool click 1
check "a pull request is opened" "$(until_ok 'grep -q -- "--head=main" $dir/gh-was-told')"
check "and shown in the browser" "$(until_ok 'grep -q https://example.com/pull/1 $dir/opened')"

mkdir .rustro; echo 'echo set-up > made-by-setup' > .rustro/setup; git add -A; git commit -qm setup
at 229 60; xdotool click 1; sleep 0.5; xdotool type --delay 30 'new job'; xdotool key Return
tree=$RUSTRO_HOME/worktrees/demo/new-job
check "a worktree is made" "$(until_ok '[ -e $tree/.rustro/setup ]')"
picture 8-setup
check "nothing runs unasked" "$([ -e "$tree/made-by-setup" ] && echo no || echo yes)"
at 351 160; xdotool click 1
check "the setup runs once approved" "$(until_ok '[ -e $tree/made-by-setup ]')"
picture 9-setup-ran

c=$("$bin/rustro" start "$dir/demo" claude)
check "the agent tells its conversation" "$(until_ok "'$bin/rustro' list --json | grep -q '\"can_continue\": *true'")"
"$bin/rustro" send "$c" x; until_ok "'$bin/rustro' list | grep -q 'claude Ended'" >/dev/null
at 100 149; xdotool click 1
picture 10-ended
at 335 19; xdotool click 1
check "an ended session is gone on with" "$(until_ok "'$bin/rustro' show $((c+1)) | grep -q 'started with: --resume conversation-7'")"
picture 11-continued

xdotool windowclose "$w"; check "the app ends with its window" "$(until_ok "! kill -0 $app")"
check "the sessions go on" "$("$bin/rustro" show "$s" | grep -q end-55 && echo yes || echo no)"
"$bin/rustro" shutdown; sleep 1
open_window
check "the app starts the server" "$(until_ok "'$bin/rustro' list | grep -q demo")"
picture 12-after-a-restart
kill -0 $app 2>/dev/null; check "it still runs" "$([ $? = 0 ] && echo yes || echo no)"
if grep -qi panicked "$out/app.log"; then check "no panic" no; fi
kill $app; "$bin/rustro" shutdown
exit $bad
