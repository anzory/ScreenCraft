# ScreenCraft development

## Protect the user's active desktop

Default to short, low-impact background checks, including when working autonomously.
These rules apply to builds, tests, helpers and their child processes.

- Keep the user's foreground window, keyboard focus, pointer, clipboard and audio
  settings untouched. Do not open visible consoles, windows, browsers or dialogs.
  Use the existing terminal or a hidden process with redirected I/O.
- Use synthetic data and isolated temporary files. Do not capture the user's screen,
  input, microphone, camera or system audio. Do not send media to external services.
  Local streaming checks may use synthetic frames on loopback only.
- Use low priority, one build job and one test thread. Bound CPU, memory and
  duration. Pause or defer work on a busy machine. A headless test can still be
  expensive or access devices. Check what it actually runs before starting it.
- Get explicit approval for the specific time and scope before interactive tests,
  Windows Sandbox or VM launches, hardware capture, heavy builds, full workspace
  suites, sustained encoding, GPU stress or long runs. Being away from the
  computer or asking for autonomous work does not waive this rule.
- If isolation or resource limits cannot be enforced, skip that check and explain
  what remains unverified. Never relax limits silently or enable capture permissions.

For routine verification use the bounded checks in [screencraft-bench](crates/bench/README.md).
