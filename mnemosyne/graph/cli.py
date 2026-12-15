"""
CLI for the knowledge graph query tool.

Installed as ``mnemosyne-query`` console_scripts entry point.
Also delegated to by ``python -m mnemosyne.graph.knowledge_graph``.
"""

import argparse
import json

QUERY_SYNTAX = """\
Query Syntax:
  search:TERM                      Fuzzy search across all entities
  entity:TYPE[NAME]                Lookup entity by type and name (* wildcard)
  entity:TYPE[NAME]@session:SID    Scope query to a specific session
  entity:TYPE[NAME]@project:PID    Scope query to a specific project
  relation:TYPE                    List all relations of a given type
  path:FROM,TO                     Shortest path between two entities (name or id)

Entity types: function, class, module, api, bug, feature, test, dependency,
              task, person, place, event, habit, preference, note,
              statute, clause, case, party, obligation, deadline, contract

Examples:
  mnemosyne-query --stats
  mnemosyne-query --query "search:authenticate"
  mnemosyne-query --query "entity:function[parse_config]"
  mnemosyne-query --query "relation:calls"
  mnemosyne-query --query "path:get_user,authenticate"

Output: JSON to stdout.
  --stats: {"entities": N, "relations": N, "by_type": {...}, "density": F}
  --query: {"type": "..., "term": "...", "results": [{id, type, name, properties, ...}]}

Isolated channels:
  work-slack content is never returned here or counted in --stats. Query it
  with `mnemosyne-slack query`. Naming it explicitly (@channel:work-slack)
  returns {"error": "slack_isolated"} and exits 2.
"""


def main(argv=None, *, project_hash=None):
    """Knowledge Graph CLI entry point."""
    parser = argparse.ArgumentParser(
        prog="mnemosyne-query",
        description="Query the knowledge graph",
        formatter_class=argparse.RawDescriptionHelpFormatter,
        epilog=QUERY_SYNTAX,
    )
    parser.add_argument("--query", help="Query expression (see syntax below)")
    parser.add_argument("--stats", action="store_true", help="Show graph statistics as JSON")
    parser.add_argument("--db-path", help="Knowledge graph database path")
    parser.add_argument(
        "--examples", action="store_true",
        help="Show query syntax and examples",
    )

    args = parser.parse_args(argv)

    if args.examples:
        print(QUERY_SYNTAX.strip())
        return

    from mnemosyne.graph.knowledge_graph import KnowledgeGraph

    kg = KnowledgeGraph(args.db_path)

    try:
        if args.stats:
            print(json.dumps(kg.get_stats(), indent=2))
        elif args.query:
            scope_id = None
            if project_hash:
                project = kg.get_project_by_hash(project_hash)
                if project is not None:
                    scope_id = project["scope_id"]
                    if not scope_id:
                        raise SystemExit(
                            f"error: project '{project['project_name']}' is registered without "
                            f"a scope in {kg.db_path}. Pass --project NAME to choose a scope "
                            "or --global to search all projects."
                        )
            result = kg.query(args.query, scope_id=scope_id)
            print(json.dumps(result, indent=2, default=str))
            if result.get("error") == "slack_isolated":
                return 2
        else:
            parser.print_help()
    finally:
        kg.close()
    return 0


if __name__ == "__main__":
    main()
