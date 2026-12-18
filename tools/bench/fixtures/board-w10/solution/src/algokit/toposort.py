"""Topological order with alphabetical tie-breaks."""

import heapq


def toposort(deps: dict[str, list[str]]) -> list[str]:
    nodes = set(deps)
    for before in deps.values():
        nodes.update(before)
    waiting = {n: set(deps.get(n, [])) for n in nodes}
    dependents: dict[str, list[str]] = {n: [] for n in nodes}
    for n, before in waiting.items():
        for b in before:
            dependents[b].append(n)
    ready = [n for n, before in waiting.items() if not before]
    heapq.heapify(ready)
    order = []
    while ready:
        n = heapq.heappop(ready)
        order.append(n)
        for d in dependents[n]:
            waiting[d].discard(n)
            if not waiting[d]:
                heapq.heappush(ready, d)
    if len(order) != len(nodes):
        raise ValueError("dependency cycle")
    return order
