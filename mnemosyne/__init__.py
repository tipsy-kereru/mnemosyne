"""
Mnemosyne Knowledge Graph - Local-first knowledge memory for AI agents.
"""

from importlib.metadata import PackageNotFoundError, version

try:
    __version__ = version("mnemosyne-kg")
except PackageNotFoundError:
    __version__ = "0.0.0+unknown"

from mnemosyne.graph.knowledge_graph import Entity, Relation, Scope, KnowledgeGraph
from mnemosyne.graph.scope_manager import ScopeManager

__all__ = [
    "KnowledgeGraph",
    "ScopeManager",
    "Entity",
    "Relation",
    "Scope",
    "__version__",
]
