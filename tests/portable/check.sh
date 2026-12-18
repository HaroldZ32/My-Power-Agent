#!/bin/sh
set -eu
for tool in git node npm pi python3 jq cargo rustc gcc codex agy dsh; do
  if command -v "$tool"; then echo "unexpected tool $tool"; exit 1; fi
done
if [ -n "${MPA_RELEASE_URL:-}" ]; then
  curl -fsSL file:///test-install.sh | sh
  unset LD_LIBRARY_PATH
  PATH=/usr/bin:/bin
else
  mkdir release
  tar -xzf /dist/agent-channel-Linux-x86_64.tar.gz -C release
  test ! -e release/runtime/node_modules
  test "$(ls release/runtime/bin)" = "$(printf 'git\nnode')"
  ./release/mpa install
fi
export PATH="$HOME/.local/bin:$PATH"
mpa git --version
# Only the Git executable is shipped. The local snapshot backend needs all
# of these operations to work without system git-core helpers.
commands=$(mpa git --list-cmds=builtins)
for op in fast-import ls-tree cat-file show-ref update-ref repack pack-objects prune prune-packed; do
  printf '%s\n' "$commands" | grep -qx "$op"
done
tools=$HOME/.local/share/my-power-agent/tools/base
for tool in pi dsh agy codex; do
  test ! -e "$tools/bin/$tool"
  test ! -e "$HOME/.local/bin/$tool"
done
test ! -e "$tools/node_modules"
test ! -e "$HOME/.pi"
export MPA_LANG=zh
mpa demo
cd mpa-demo
mpa status | grep '本地队列已就绪'
test -z "$(mpa git status --porcelain)"
if [ -z "${MPA_PI_BIN:-}" ]; then
  mpa doctor | grep '本地模式'
  if mpa init >/tmp/init.log 2>&1; then exit 1; fi
  grep '未找到 AI 工具' /tmp/init.log
  if mpa start; then exit 1; fi
  mpa status | grep '自动执行已关闭'
  exit 0
fi

# Optional test with a separately mounted Pi installation and loopback provider.
"$tools/bin/node" "$MPA_PI_BIN" --version
mpa doctor
mpa init pi
mpa task "Verify the leader identity" | grep READY
leader=$(mpa status | awk '/负责人 #/ {print substr($2,2)}')
test -n "$leader"
mkdir -p "$HOME/.pi/agent"
echo '{"providers":{"test":{"baseUrl":"http://127.0.0.1:8787/v1","api":"openai-completions","apiKey":"test","models":[{"id":"fixture"}]}}}' > "$HOME/.pi/agent/models.json"
echo '{"defaultProvider":"test","defaultModel":"fixture"}' > "$HOME/.pi/agent/settings.json"
"$tools/bin/node" /test/provider.mjs "$leader" &
sleep 1
mpa start
i=0
while [ "$i" -lt 45 ]; do
  mpa status > /tmp/status.txt
  if grep -q SUBMITTED /tmp/status.txt; then break; fi
  if grep -q FAILED /tmp/status.txt; then break; fi
  i=$((i+1))
  sleep 1
done
cat /tmp/status.txt
cat "$HOME/.local/state/my-power-agent/daemon.log"
grep -q "Verified identity $leader" /tmp/status.txt
mpa stop
mpa accept "$(awk '/^WO-.*SUBMITTED/ {print $1}' /tmp/status.txt)" 'OK' | grep ACCEPTED
