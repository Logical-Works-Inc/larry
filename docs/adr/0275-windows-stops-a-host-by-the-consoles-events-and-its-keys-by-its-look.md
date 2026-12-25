---
type: ADR
title: "ADR 0275: on Windows the console's events stop larry, and a running host sees its key commands"
description: Which events drain larry serve and end the terminal interface on Windows, what fits the five seconds before a kill, and why a running host there takes up a key command with no signal.
resource: /docs/adr/0275-windows-stops-a-host-by-the-consoles-events-and-its-keys-by-its-look.md
tags: [larry, adr, windows, serve, tenant-keys, revoke, shutdown]
generated: {by: claude-code, at: 2026-12-25}
verified: {by: claude-code, method: "the key commands and the bound on the drain in simulation on Linux, 2026-12-25; the console's events on no Windows yet"}
status: proposed
stale_after: 2027-06-25
sources: [larry#1091, larry#1068, larry#210, larry#1085, ADR 0040, ADR 0139, ADR 0269, ADR 0274, "tokio 1.54.1 src/signal/windows/sys.rs", "https://learn.microsoft.com/windows/console/handlerroutine", "https://learn.microsoft.com/windows/console/setconsolectrlhandler"]
---

# 0275: on Windows the console's events stop larry, and a running host sees its key commands

Status: proposed, 2026-12-25 (larry#1091). Amends ADR 0040 and ADR 0274 for Windows alone.

## Context

Windows has no SIGTERM and no SIGHUP. A console program is told of Ctrl-C, Ctrl-Break, its console's
close, a logoff and a shutdown by a handler. After a close Windows waits about five seconds and kills the
process, or kills it at once when the handler returns. Larry heard Ctrl-C alone, so all else cut a run in
the middle. A key made, rotated or revoked beside a host was taken up at its next start only, although the
host opened its store each second (ADR 0274).

## Decision

- `src/console.rs` registers the five events for `larry serve` and for the terminal interface.
- The runtime's handler parks its thread for a close, a logoff and a shutdown, so the process lives until
  it ends itself. It does so only while somebody still waits for that event. An event with no receiver
  goes to the system's handler, which ends the process at once. So the receivers live until the drain,
  the last line and the store are done, and a second Ctrl-C or Ctrl-Break cuts nothing.
- Ctrl-C and Ctrl-Break leave the drain the time it needs, as SIGTERM does. The other three, as the stop itself or
  during a drain that a Ctrl-C or Ctrl-Break began, leave about five seconds: the host prints its request
  totals once the drain is over or two seconds have passed. The line writer has two seconds of its own,
  so the lines are out before the kill. The totals are said once: a request that ends after that
  line has its answer and is not in them.
- The terminal interface lets go of Ctrl-C once the screen is back, so that it ends a slow way out as
  SIGINT does on Unix. The other four stay: they are what SIGTERM and SIGHUP are there.
- What does not fit is cut as `kill -9` cuts it: a request still under way, a run, the sealing of its
  report. The journal and the store survive that, and the next start settles the run.
- On Windows the look that the host takes each second compares the store's key epoch with the one its
  keys were read under, and has the keys read again when they differ. A read takes its epoch before its
  rows, so a command that lands while it runs is seen by the next look. A read that fails follows ADR
  0269: no key is admitted, it is said once, and it is tried again.
- One look asks for one read at most, however many commands ran since the last. So a hundred keys made in a
  row give at most one reload line and one totals line a second. `reload_total` counts these reads as
  it counts a SIGHUP's.
- On Linux and macOS nothing changes: a key command waits for SIGHUP (ADR 0040).
- `larry serve revoke` says which of the two holds on the system it runs on.

## Consequences

- A logoff and a shutdown are registered, and may never arrive. Microsoft documents that a console program
  that loads `user32.dll` is not called for these two, and larry.exe loads it through its terminal
  library. Such a program is ended as by a kill, which loses nothing the store or the journal
  holds, but prints no totals. A hidden window that hears `WM_ENDSESSION`, or a late load of that library,
  would change this; the first is foreign code and belongs to the estate.
- A host that runs as a service may get the logoff event of any person, which the system's own handler
  ignores in a service. Larry would stop. It is no service today; one that is to be must not wait for it.
- A test sends Ctrl-Break and closes a console through PowerShell, since the call is foreign code and
  `unsafe` is forbidden here. Ctrl-C reaches every process of a console, and no test raises a logoff or a
  shutdown, so these three share the code of the two that are tested and have no test of their own.
- A person who is used to SIGHUP as the moment a revoke counts has no such moment on Windows.

## Rejected

- A file or a named pipe that asks for a reload on Windows: a second step a person can forget.
- To follow key commands on every system: ADR 0040 makes the signal the operator's moment to act.
- To wait for a pause in the commands before a read: a steady writer would keep a revoked key alive.
- To cut the drain at two seconds for Ctrl-C as well: nobody kills the host then, and a run would be lost.

## Falsifiers

- `serve::reloads::sim` (`sim_a_host_without_a_signal_takes_up_every_key_command_at_its_next_look`,
  `sim_a_revoke_that_lands_while_a_read_runs_is_seen_by_the_next_look`,
  `sim_a_key_command_whose_read_fails_admits_no_one_and_is_said_once`,
  `sim_a_host_with_a_signal_leaves_key_commands_to_it`).
- `serve::signals::tests` (`a_drain_is_cut_short_only_by_an_ending_and_only_past_its_grace`).
- `tests/serve_journey/stop.rs` (`a_second_stop_cuts_nothing_the_first_one_drains`; on Windows
  `a_closed_console_drains_the_host_and_exits_zero`,
  `a_closed_console_says_the_totals_before_the_system_kills_the_host`,
  `a_console_closed_during_a_drain_says_the_totals_and_cuts_no_answer`,
  `a_running_host_takes_up_every_key_command_by_itself`).
- `tui::stop::console_tests` (`a_frame_that_ends_first_is_no_stop`, on Windows). No test raises an event for
  the terminal interface: that one ends its frame, and that a Ctrl-C ends a slow way out, are read from the code.
