---
name: ship-systems
description: Use when working on Cruise Ship Simulator ship systems, alarms, or safety systems (Spirit class, Project 2026); guides Roblox Luau architecture for modular, testable alarm and safety systems.
---

# Ship Systems

Guidance for Tableboard Studios' Cruise Ship Simulator work, especially the Spirit class and its Safety Systems and alarms.

## When To Use

- Building or changing alarm, detection, or safety systems on a ship.
- Designing new ship compartments, sensors, or hull systems for the Spirit class.
- Debugging alarm behavior, escalation, or alert routing.

## How To Work

- One module per system: detection, alarm logic, alert routing, and player-facing UI stay separate, each with a single owner script.
- Alarms are a state machine: normal, warning, critical, and acknowledged. Every transition is explicit, logged, and testable; no hidden timers scattered across scripts.
- Escalation has priorities: a critical alarm (fire, flooding, hull breach) always preempts a warning, and acknowledged alarms keep a visible indicator until the fault clears.
- Simulate faults, not just success: every safety system needs a test path that fires it without breaking the ship.
- Keep state on the server; the client only renders what the server reports, and anything crossing a RemoteEvent is validated.
- Performance matters on a crowded ship: no per-frame allocations in sensor loops, batch alerts, and clean up connections on teardown.

Pair this skill with the `tableboard` agent for hands-on Luau work and the `/luau` command for review.
