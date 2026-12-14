---
description: Tide board router (show, add, update, rm, replan, new, plan, run, work)
argument-hint: '[show|add|update|rm|replan|new|plan|run|work] [request]'
---

Follow the board skill with `$ARGUMENTS`. A leading mode word picks that mode explicitly; otherwise infer the mode from the request with the skill's decision table. With no arguments, use show. If the mode is not allowed for this session, say why and offer an allowed one.
