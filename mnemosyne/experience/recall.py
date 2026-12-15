"""Derive recommendations from current evidence, never from private text of peers."""

from __future__ import annotations

import json
import time
from collections import defaultdict

from mnemosyne._topology import connected_components
from mnemosyne.evidence.search import _term_matches, tokenize


def _matches(terms, *fields):
    words = tokenize(" ".join(fields))
    return sum(any(_term_matches(word, term) for word in words) for term in terms)


def _view(node):
    # This allowlist is the only segment content that may cross owners.
    return {k: node[k] for k in ("id", "owner", "role", "event_type", "outcome", "brief")}


def _neighbors(nodes):
    edges = defaultdict(list)
    for key, node in nodes.items():
        for link in node["links"]:
            target = link["target"]
            if target in nodes:
                edges[key].append((target, link["type"], "out"))
                edges[target].append((key, link["type"], "in"))
    return edges


def _expand(nodes, edges, seeds, hops):
    frontier = [s["id"] for s in seeds]
    seen = set(frontier)
    for depth in range(1, hops + 1):
        following = []
        for key in frontier:
            for target, relation, direction in sorted(edges[key]):
                if target in seen:
                    continue
                seen.add(target)
                following.append(target)
                yield {**_view(nodes[target]), "via": key, "relation": relation,
                       "direction": direction, "hop": depth}
                if len(following) == 2:
                    break
            if len(following) == 2:
                break
        frontier = following


def _collaborations(nodes):
    # A list of recipients alone is not evidence that a pair/team collaborated.
    neighbors = defaultdict(list)
    for key, node in nodes.items():
        if len(node["members"]) == 1:
            continue
        for link in node["links"]:
            target = nodes.get(link["target"])
            if target and target["members"] == node["members"]:
                neighbors[key].append(target["id"])
                neighbors[target["id"]].append(key)
    for component in connected_components(neighbors):
        witnesses = {}
        for key in sorted(component):
            witnesses[nodes[key]["owner"]] = key
        if len(witnesses) == len(nodes[component[0]]["members"]):
            for member in component:
                yield member, witnesses


def _patterns(node, nodes):
    if "trigger" in node:
        yield node["trigger"], node["recommendation"], []
        return
    # Mine typed transitions, not old file names, commands or transcript fragments.
    for link in node["links"]:
        prior = nodes.get(link["target"])
        if prior and prior["members"] == node["members"]:
            trigger = f"{prior['role']}:{prior['event_type']} ({prior['outcome']})"
            action = f"{node['role']}:{node['event_type']} [{link['type']}]"
            yield trigger, action, [prior["id"]]


def _normalize(value):
    return " ".join(value.casefold().split())


def _insights(nodes, team, terms, now, role_filter):
    witnesses = dict(_collaborations(nodes))
    groups = defaultdict(dict)
    for node in nodes.values():
        members = tuple(node["members"])
        if node["outcome"] == "pending" or not set(members).issubset(team):
            continue
        if role_filter and len(members) == 1 and node["role"] != role_filter:
            continue
        if len(members) > 1 and node["id"] not in witnesses:
            continue
        if any(link["target"] not in nodes for link in node["links"]):
            continue
        for trigger, action, refs in _patterns(node, nodes):
            group = groups[members, node["role"], _normalize(trigger), _normalize(action)]
            # A retry within the same task must never inflate support.
            old = group.get(node["task"])
            if old is None or (node["updated"], node["id"]) > (old[0]["updated"], old[0]["id"]):
                group[node["task"]] = node, trigger, action, refs

    ranked = []
    for (members, role, _, _), tasks in groups.items():
        if len(tasks) < 2:
            continue
        successes = []
        strength = 0.0
        for node, trigger, action, refs in tasks.values():
            # 90-day half-life; fresh failures count against old successes.
            weight = 0.5 ** (max(0, now - node["updated"]) / (90 * 86400))
            if node["outcome"] == "success":
                strength += weight
                successes.append((node["updated"], node["id"], trigger, action, refs))
            else:
                strength -= weight
        if len(successes) < 2 or strength < 0.5:
            continue
        successes.sort(reverse=True)
        _, _, trigger, action, _ = successes[0]
        relevance = _matches(terms, role, trigger, action)
        if not relevance:
            continue
        scope = "private" if len(members) == 1 else "pairwise" if len(members) == 2 else "subteam"
        evidence = []
        for _, key, _, _, refs in successes[:5]:
            evidence.extend([key, *refs, *witnesses.get(key, {}).values()])
        confidence = min(0.95, strength / (len(tasks) + 1))
        ranked.append((relevance, confidence, {
            "scope": scope, "members": members, "role": role, "trigger": trigger,
            "recommendation": action, "support": len(successes), "confidence": round(confidence, 4),
            "evidence": list(dict.fromkeys(evidence)),
        }))
    ranked.sort(key=lambda r: (-r[0], -r[1], r[2]["evidence"][0]))
    quota = {"private": 2, "pairwise": 1, "subteam": 1}
    for _, _, insight in ranked:
        if quota[insight["scope"]]:
            quota[insight["scope"]] -= 1
            yield insight


def recall(records, team, terms, role, hops, budget):
    result = {"segments": [], "hints": [], "insights": []}
    if records is None:
        return result
    nodes = {node["id"]: node for node in records.visible(team)}
    matches = []
    for node in nodes.values():
        if node["owner"] != records.binding.caller or (role and node["role"] != role):
            continue
        score = _matches(terms, node["role"], node["event_type"], node["brief"],
                         node.get("trigger", ""), node.get("recommendation", ""),
                         node["private"].get("raw", ""))
        if score:
            matches.append((score, node["outcome"] == "success", node["updated"], node["id"]))
    matches.sort(reverse=True)

    def append(section, card):
        nonlocal budget
        size = len(json.dumps(card, ensure_ascii=False))
        if size <= budget:
            result[section].append(card)
            budget -= size
            return True
        return False

    for *_, key in matches[:2]:
        node = nodes[key]
        card = {**_view(node), "task_id": node["task"], **node["private"]}
        if not append("segments", card) and "raw" in card:
            del card["raw"]
            append("segments", {**card, "raw_omitted": True})
    for insight in _insights(nodes, team, terms, time.time(), role):
        append("insights", insight)
    seeds = result["segments"]
    if seeds:
        # Broaden a sparse match but avoid spending two hops on dense matches.
        depth = hops or (2 if len(seeds) == 1 else 1)
        for hint in _expand(nodes, _neighbors(nodes), seeds, depth):
            if not append("hints", hint):
                break
    return result
