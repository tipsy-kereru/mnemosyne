"""Graph operations on already-filtered rows, independent of the storage backend."""

from collections import defaultdict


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


def shortest_path(start, end, edges):
    """Match the Rust reader's directed BFS and row-order tie breaking."""
    if start == end:
        return [start], []
    outgoing = defaultdict(dict)
    incoming = defaultdict(list)
    for source, target, label in edges:
        # Parallel rows keep the first neighbor position and the last visible label.
        if target not in outgoing[source]:
            incoming[target].append(source)
        outgoing[source][target] = label

    forward, backward = [start], [end]
    pred, succ = {start: start}, {end: end}
    while forward and backward:
        # Expand the smaller layer; ties go forward.
        if len(forward) <= len(backward):
            layer, forward = forward, []
            following, neighbors, seen, other = forward, outgoing, pred, succ
        else:
            layer, backward = backward, []
            following, neighbors, seen, other = backward, incoming, succ, pred
        for node in layer:
            for neighbor in neighbors.get(node, ()):
                if neighbor in seen:
                    continue
                seen[neighbor] = node
                if neighbor in other:
                    path = [neighbor]
                    while path[-1] != start:
                        path.append(pred[path[-1]])
                    path.reverse()
                    while path[-1] != end:
                        path.append(succ[path[-1]])
                    return path, [outgoing[a][b] for a, b in zip(path, path[1:])]
                following.append(neighbor)
    return [], []
