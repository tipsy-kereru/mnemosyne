"""Graph operations on already-filtered rows, independent of the storage backend."""

from collections import defaultdict, deque


def connected_components(neighbors):
    """Yield each group in an undirected adjacency list, including isolates."""
    seen = set()
    for start in neighbors:
        if start in seen:
            continue
        seen.add(start)
        group = [start]
        for node in group:
            for other in neighbors[node]:
                if other not in seen:
                    seen.add(other)
                    group.append(other)
        yield group


def shortest_path(starts, targets, edges):
    """Directed BFS with starts and visible relations supplied in ID order."""
    for start in starts:
        if start in targets:
            return [start], []
    outgoing = defaultdict(dict)
    for source, target, label in edges:
        outgoing[source].setdefault(target, label)

    parent = dict.fromkeys(starts)
    queue = deque(starts)
    while queue:
        node = queue.popleft()
        for neighbor in outgoing.get(node, ()):
            if neighbor in parent:
                continue
            parent[neighbor] = node
            if neighbor in targets:
                path = [neighbor]
                while parent[path[-1]] is not None:
                    path.append(parent[path[-1]])
                path.reverse()
                return path, [outgoing[a][b] for a, b in zip(path, path[1:])]
            queue.append(neighbor)
    return [], []
