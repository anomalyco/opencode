---
description: review changed Luau code for Roblox-specific issues
model: google/gemini-3.8-flash
subtask: true
---

review the Luau (.luau, .rbxmx, .server.lua) files in the current change for Roblox-specific problems: deprecated or removed APIs, per-frame allocations and other hot-path performance issues, unvalidated RemoteEvent/RemoteFunction traffic, connections or instances never cleaned up, and task-library misuse. Report findings grouped by file with the line and a concrete fix, and say which findings matter most first.
