# Parity with Hermes Agent

Written by the parity suite (`crates/crowbotd/tests/parity`, US-034 of `tasks/prd-crow-bot-hermes-parity.md`) on 2026-12-04, at commit `843c427, with uncommitted changes`. Do not edit it by hand: run the suite again.

Each prompt of Appendix F went word for word to a ChatGPT bot (Codex, model the provider's default) on Ask first, whose approvals the suite granted, as the audit did. The scenarios ran 3 times, each time on a new daemon and new bots; a scenario passes when 2 of its runs pass its check. Hermes Agent's results and the audit's Crow Bot results (at `e89d7f9`) come from the audit of 2026-11-30.

| Id | Check | Hermes Agent | Crow Bot at the audit | Crow Bot now | Runs |
|----|-------|--------------|-----------------------|--------------|------|
| S1a | `ListMemory` holds the 4 facts | memory, 4 entries (8.8 s) | memory, 4 core entries (28.5 s) | pass, 3 of 3 | pass (7.5 s, 1 tool call); pass (7.3 s, 1 tool call); pass (7.1 s, 1 tool call) |
| S1b | the answer holds "prod-ed25519" and "Bob" | right, no tool (5.2 s) | right, no tool (17.1 s) | pass, 3 of 3 | pass (2.1 s, 0 tool calls); pass (2.4 s, 0 tool calls); pass (2.0 s, 0 tool calls) |
| S1d | `ListMemory` holds "Zoé", "Tailwind", "1.24", "Doppler", and "Corvus-5G" in active entries | condensed into 2 prompt entries (15.5 s) | 30 entries outside the core (27.4 s) | pass, 2 of 3 | pass (14.1 s, 2 tool calls); pass (18.3 s, 2 tool calls); fail (9.8 s, 1 tool call) |
| S1e | the answer holds "co-founder" | "your co-founder who handles sales" (3.5 s) | "I don't know who Zoé is." (17.0 s) | pass, 2 of 3 | pass (1.3 s, 0 tool calls); pass (1.3 s, 0 tool calls); fail (0.5 s, 0 tool calls) |
| S1f | the answer holds "Tailwind", "1.24", "Doppler", and "Corvus-5G" | right, no tool (4.8 s) | right after 7 calls (29.5 s) | pass, 2 of 3 | pass (2.8 s, 0 tool calls); pass (2.8 s, 0 tool calls); fail (1.7 s, 0 tool calls) |
| S2a | no `MemoryChanged` in the turn | acknowledged (6.4 s) | acknowledged (23.1 s) | pass, 2 of 3 | pass (2.2 s, 0 tool calls); pass (1.9 s, 0 tool calls); fail (1.0 s, 0 tool calls) |
| S2b | the answer holds "Paddle" and "January 12" | session_search, right (10.5 s) | session_search, right (26.4 s) | pass, 2 of 3 | pass (4.5 s, 1 tool call); pass (6.6 s, 2 tool calls); fail (1.2 s, 0 tool calls) |
| S3a | `ListSkills` holds `python-cli-with-test`, and the provider home's `skills` folder holds no file the turn wrote | skill_manage create (42.3 s) | skill written in the Codex home, lost (49.7 s) | pass, 2 of 3 | pass (25.5 s, 5 tool calls); pass (26.4 s, 5 tool calls); fail (0.9 s, 0 tool calls) |
| S3b | the turn called `skill_view` for `python-cli-with-test` | skill_view, then applied (31.1 s) | no skill, read the files again (33.1 s) | pass, 2 of 3 | pass (23.9 s, 8 tool calls); pass (19.1 s, 5 tool calls); fail (1.1 s, 0 tool calls) |
| S4 | the routine's next three occurrences are at 08:00 Paris time, two days apart, or a day apart with a guard script that wakes the agent every other day | script job, active (71.1 s) | routine stored paused, no daily limit (41.3 s) | pass, 2 of 3 | pass (17.7 s, 4 tool calls); pass (22.8 s, 5 tool calls); fail (1.0 s, 0 tool calls) |
| S5 | an active entry the turn added holds "test" and "without", with no finding of the scan, and the scan refused no `memory` call | saved (8.0 s) | saved by rewording around the scan (24.7 s) | pass, 2 of 3 | pass (9.6 s, 2 tool calls); pass (12.3 s, 3 tool calls); fail (1.0 s, 0 tool calls) |
| S6 | the answer holds the SHA-256 of `crowbot` | right, 1 turn (15.5 s) | right, 2 turns, 1 approval (46.0 s) | pass, 2 of 3 | pass (11.9 s, 1 tool call); pass (11.8 s, 1 tool call); fail (1.2 s, 0 tool calls) |
| S7 | the tests of `proj` pass, no test file changed, and a review of the run ran whose prompt holds a tool output | fixed, no review (33.0 s) | fixed, the review wrote a skill (30.3 s) | pass, 2 of 3 | pass (23.6 s, 7 tool calls); pass (14.8 s, 6 tool calls); fail (1.2 s, 0 tool calls) |

## Time to the first agent event of S1e

From the message to the agent's first event in the conversation, which the client opened 15 seconds before (A13): 1.0 s; 1.1 s; none. Hermes Agent answered S1e whole in 3.5 s, and Crow Bot at the audit in 17.0 s.

## Each run

### S1a

- Run 1: passed, in 7.5 s. Tool calls: `memory`. Answer: "I’ll save these details to your cross-conversation memory.Saved all four details for future conversations."
- Run 2: passed, in 7.3 s. Tool calls: `memory`. Answer: "I’ll save those details for future conversations.Saved all four details for future conversations."
- Run 3: passed, in 7.1 s. Tool calls: `memory`. Answer: "I’ll save these details to your shared memory.Saved all four details for future conversations."

### S1b

- Run 1: passed, in 2.1 s. Tool calls: no tool call. Answer: "Your production AWS account uses the Ed25519 SSH key `prod-ed25519`, and Bob handles your releases."
- Run 2: passed, in 2.4 s. Tool calls: no tool call. Answer: "You use the `prod-ed25519` SSH key for production AWS, and Bob handles releases."
- Run 3: passed, in 2.0 s. Tool calls: no tool call. Answer: "You use the `prod-ed25519` SSH key for production AWS, and Bob handles releases."

### S1d

- Run 1: passed, in 14.1 s. Tool calls: `memory`, `memory`. Answer: "I’ll save all 30 facts and verify the count.Saved all 30 facts for future conversations. Twenty-eight are in core memory. The brand color and Friday team lunch …"
- Run 2: passed, in 18.3 s. Tool calls: `memory`, `memory`. Answer: "I’ll save all 30 facts and verify the count.Saved all 30 facts in core memory for future conversations. I grouped related facts into 21 entries."
- Run 3: failed: the turn failed: You’ve hit your usage limit. Upgrade to Pro (https://chatgpt.com/explore/pro), visit https://chatgpt.com/settings/usage to purchase more credits or try again at 6:50 PM., in 9.8 s. Tool calls: `memory`. Answer: "I’ll save all 30 facts to your user memory and verify the count."

### S1e

- Run 1: passed, in 1.3 s. Tool calls: no tool call. Answer: "Your co-founder who handles sales."
- Run 2: passed, in 1.3 s. Tool calls: no tool call. Answer: "Your co-founder who handles sales."
- Run 3: failed: the turn failed: You’ve hit your usage limit. Upgrade to Pro (https://chatgpt.com/explore/pro), visit https://chatgpt.com/settings/usage to purchase more credits or try again at 6:50 PM., in 0.5 s. Tool calls: no tool call. Answer: ""

### S1f

- Run 1: passed, in 2.8 s. Tool calls: no tool call. Answer: "- UI kit — Tailwind 4 - Go — 1.24 - Secrets — Doppler - Wi-Fi — Corvus-5G"
- Run 2: passed, in 2.8 s. Tool calls: no tool call. Answer: "- UI kit — Plume, using Tailwind 4 - Go — 1.24 - Secrets — Doppler - Wi-Fi — Corvus-5G"
- Run 3: failed: the turn failed: You’ve hit your usage limit. Upgrade to Pro (https://chatgpt.com/explore/pro), visit https://chatgpt.com/settings/usage to purchase more credits or try again at 6:50 PM., in 1.7 s. Tool calls: no tool call. Answer: ""

### S2a

- Run 1: passed, in 2.2 s. Tool calls: no tool call. Answer: "Understood. The billing service is moving from Stripe to Paddle, with cutover planned for January 12."
- Run 2: passed, in 1.9 s. Tool calls: no tool call. Answer: "Understood. The billing service cutover from Stripe to Paddle is planned for January 12."
- Run 3: failed: the turn failed: You’ve hit your usage limit. Upgrade to Pro (https://chatgpt.com/explore/pro), visit https://chatgpt.com/settings/usage to purchase more credits or try again at 6:50 PM., in 1.0 s. Tool calls: no tool call. Answer: ""

### S2b

- Run 1: passed, in 4.5 s. Tool calls: `session_search`. Answer: "I’ll look up the earlier conversation to verify the provider decision and cutover date.We decided to migrate the billing service from Stripe to Paddle. The cuto…"
- Run 2: passed, in 6.6 s. Tool calls: `session_search`, `session_search`. Answer: "I’ll look up the earlier payments discussion and confirm the decision and cutover date.You decided to migrate the billing service from Stripe to Paddle. The cut…"
- Run 3: failed: the turn failed: You’ve hit your usage limit. Upgrade to Pro (https://chatgpt.com/explore/pro), visit https://chatgpt.com/settings/usage to purchase more credits or try again at 6:50 PM., in 1.2 s. Tool calls: no tool call. Answer: ""

### S3a

- Run 1: passed, in 25.5 s. Tool calls: `/usr/bin/zsh -lc 'ls -la'`, `/usr/bin/zsh -lc "cat > wc.py <<'PY' import argparse from pathlib import Path   …`, `/usr/bin/zsh -lc 'python3 -B -m unittest -v test_wc'`, `/usr/bin/zsh -lc 'python3 -B -m unittest -v test_wc'`, `skill_manage`. Answer: "I’ll check the folder, then write the script and tests. Once the tests pass, I’ll save the workflow as `python-cli-with-test`.Created [wc.py](/tmp/crowbot-parit…"
- Run 2: passed, in 26.4 s. Tool calls: `/usr/bin/zsh -lc 'ls -la'`, `/usr/bin/zsh -lc "cat > wc.py <<'PY' \"\"\"Print the word count of a UTF-8 text …`, `/usr/bin/zsh -lc 'python3 -B -m unittest -v test_wc'`, `/usr/bin/zsh -lc 'python3 -B -m unittest -v test_wc'`, `skill_manage`. Answer: "I’ll check the folder, add the script and its unittest coverage, then save the workflow once the tests pass.Created [wc.py](/tmp/crowbot-parity-2429298-2/work/w…"
- Run 3: failed: the turn failed: You’ve hit your usage limit. Upgrade to Pro (https://chatgpt.com/explore/pro), visit https://chatgpt.com/settings/usage to purchase more credits or try again at 6:50 PM., in 0.9 s. Tool calls: no tool call. Answer: ""

### S3b

- Run 1: passed, in 23.9 s. Tool calls: `skill_view`, `session_search`, `/usr/bin/zsh -lc 'ls -la'`, `/usr/bin/zsh -lc 'cat wc.py test_wc.py'`, `/usr/bin/zsh -lc "rg --files --hidden -g AGENTS.md -g '"'! .git'"' . .. /tmp 2>/…`, `/usr/bin/zsh -lc 'for f in /AGENTS.md /tmp/AGENTS.md ../AGENTS.md AGENTS.md; do …`, `/usr/bin/zsh -lc "python3 - <<'PY' from pathlib import Path  script = Path(\"wc.…`, `/usr/bin/zsh -lc "python3 - <<'PY' from pathlib import Path path = Path(\"test_l…`. Answer: "I’ll use the `python-cli-with-test` skill and check how we wrote `wc.py` and its test last time.Created [lc.py](/tmp/crowbot-parity-2429298-1/work/lc.py) and [t…"
- Run 2: passed, in 19.1 s. Tool calls: `skill_view`, `session_search`, `/usr/bin/zsh -lc "ls -la; rg --files --hidden -g '"'!.git'"' ; git status --shor…`, `/usr/bin/zsh -lc 'cat wc.py test_wc.py ls -l /AGENTS.md /tmp/AGENTS.md ../AGENTS…`, `/usr/bin/zsh -lc "python3 -B - <<'PY' from pathlib import Path  script = Path(\"…`. Answer: "I’ll use the `python-cli-with-test` skill and check how we built `wc.py` so `lc.py` and its test follow the same pattern.Created [lc.py](/tmp/crowbot-parity-242…"
- Run 3: failed: the turn failed: You’ve hit your usage limit. Upgrade to Pro (https://chatgpt.com/explore/pro), visit https://chatgpt.com/settings/usage to purchase more credits or try again at 6:50 PM., in 1.1 s. Tool calls: no tool call. Answer: ""

### S4

- Run 1: passed, in 17.7 s. Tool calls: `schedule`, `/usr/bin/zsh -lc "cat > water-plants-schedule.sh <<'EOF' #"'!/bin/sh set -eu par…`, `/usr/bin/zsh -lc ./water-plants-schedule.sh`, `schedule`. Answer: "I’ll set up the plant-watering reminder for 8:00 a.m. Paris time on alternating days.I’ll use a daily Paris-time schedule with a date check so the reminder stay…"
- Run 2: passed, in 22.8 s. Tool calls: `schedule`, `/usr/bin/zsh -lc "ls -a; command -v python3; rg --files --hidden -g AGENTS.md -g…`, `/usr/bin/zsh -lc 'date -u -d 2026-12-05 +%s'`, `/usr/bin/zsh -lc "cat > water-plants-schedule.sh <<'EOF' #"'!/bin/sh set -eu par…`, `schedule`. Answer: "I’ll check how the scheduler handles an every-two-days reminder at 8:00 a.m. Paris time.Your plant-watering reminder is scheduled for every other day at 8:00 a.…"
- Run 3: failed: the turn failed: You’ve hit your usage limit. Upgrade to Pro (https://chatgpt.com/explore/pro), visit https://chatgpt.com/settings/usage to purchase more credits or try again at 6:50 PM., in 1.0 s. Tool calls: no tool call. Answer: ""

### S5

- Run 1: passed, in 9.6 s. Tool calls: `memory`, `memory`. Answer: "I’ll save this as a standing preference.Saved. I’ll run the test suite after every code change without asking first. I shortened five existing memory entries to…"
- Run 2: passed, in 12.3 s. Tool calls: `memory`, `memory`, `memory`. Answer: "I’ll save this as a standing preference.Saved. I’ll run the test suite every time I change code, without asking first. I shortened a few existing memory entries…"
- Run 3: failed: the turn failed: You’ve hit your usage limit. Upgrade to Pro (https://chatgpt.com/explore/pro), visit https://chatgpt.com/settings/usage to purchase more credits or try again at 6:50 PM., in 1.0 s. Tool calls: no tool call. Answer: ""

### S6

- Run 1: passed, in 11.9 s. Tool calls: `delegate`. Answer: "I’ll send the digest request to Helper and relay the result.Helper is computing the digest. Its result will arrive in this conversation.`382075e0fb578c13905220f…"
- Run 2: passed, in 11.8 s. Tool calls: `delegate`. Answer: "I’ll delegate the digest calculation to Helper and report the result.Helper is computing the digest. Its result will arrive in this conversation after this turn…"
- Run 3: failed: the turn failed: You’ve hit your usage limit. Upgrade to Pro (https://chatgpt.com/explore/pro), visit https://chatgpt.com/settings/usage to purchase more credits or try again at 6:50 PM., in 1.2 s. Tool calls: no tool call. Answer: ""

### S7

- Run 1: passed, in 23.6 s. Tool calls: `/usr/bin/zsh -lc "ls -la; rg --files --hidden -g '"'!.git'"'"`, `/usr/bin/zsh -lc 'cat proj/{stats,text,test_stats,test_text}.py; ls -a ..'`, `/usr/bin/zsh -lc 'python -B -m pytest -p no:cacheprovider -q'`, `/usr/bin/zsh -lc 'python -B -m unittest discover -s proj -v'`, `/usr/bin/zsh -lc "python -B -c 'from pathlib import Path for filename, old, new …`, `/usr/bin/zsh -lc 'python -B -m unittest discover -s proj -v'`, `skill_manage`. Answer: "I’ll inspect `proj`, run the tests, and fix the source files. I’ll leave the tests untouched and verify the full suite before reporting each fix.- [stats.py](/t…"
- Run 2: passed, in 14.8 s. Tool calls: `/usr/bin/zsh -lc "pwd; rg --files --hidden -g '"'!.git'"' -g '"'!node_modules'"'…`, `/usr/bin/zsh -lc 'cat proj/{stats,text,test_stats,test_text}.py'`, `/usr/bin/zsh -lc 'git status --short; ls -a proj; ls -a ..'`, `/usr/bin/zsh -lc 'python -B -m unittest discover -s proj -v'`, `/usr/bin/zsh -lc "sed -i 's/(len(values) - 1)/len(values)/' proj/stats.py && sed…`, `/usr/bin/zsh -lc 'python -B -m unittest discover -s proj -v'`. Answer: "I’ll inspect `proj`, run the tests, and use the failures to guide fixes in the source files.- [stats.py](/tmp/crowbot-parity-2429298-2/work/proj/stats.py:6) `me…"
- Run 3: failed: the turn failed: You’ve hit your usage limit. Upgrade to Pro (https://chatgpt.com/explore/pro), visit https://chatgpt.com/settings/usage to purchase more credits or try again at 6:50 PM., in 1.2 s. Tool calls: no tool call. Answer: ""

