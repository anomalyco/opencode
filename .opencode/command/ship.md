---
description: scaffold a Cruise Ship Simulator system in Luau
model: google/gemini-3.8-flash
subtask: true
---

Load the `ship-systems` skill first. Then scaffold a new Luau system module for the Cruise Ship Simulator from $ARGUMENTS (if no request is given, default to a general alarm system).

Follow the skill's architecture exactly: server-authoritative state, an alarm state machine (normal, caution, warning), a clean typed public API, events wired through a single BindableEvent, and cleanup on teardown. Write the module to the path in $ARGUMENTS, or `ShipSystems/<SystemName>.lua` when none is given. Report what you created and its public API.
