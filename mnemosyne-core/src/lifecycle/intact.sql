SELECT 1 FROM lifecycle_state WHERE id=1 AND writing=0 AND generation>=0
 AND wiki_dirty IN (0,1)
 AND (SELECT count(*) FROM sqlite_master WHERE type='table' AND name IN (
     'entity_history','lifecycle_state','lifecycle_sources','lifecycle_versions',
     'lifecycle_evidence','lifecycle_managed','lifecycle_legacy','lifecycle_approvals',
     'lifecycle_changes','lifecycle_jobs','lifecycle_reviews'))=11
 AND (EXISTS (SELECT 1 FROM sqlite_master WHERE name='sqlite_autoindex_lifecycle_evidence_1')
      OR (SELECT count(*) FROM sqlite_master WHERE tbl_name='lifecycle_evidence' AND
          ((type='index' AND name='lifecycle_evidence_key') OR
           (type='trigger' AND name IN ('lifecycle_key_insert','lifecycle_key_update'))))=3)
 AND (SELECT count(*) FROM sqlite_master WHERE type='trigger' AND name IN (
     'lifecycle_guard_entities_insert','lifecycle_guard_entities_update','lifecycle_guard_entities_delete',
     'lifecycle_guard_relations_insert','lifecycle_guard_relations_update','lifecycle_guard_relations_delete',
     'lifecycle_dirty_entities_insert','lifecycle_dirty_entities_update','lifecycle_dirty_entities_delete',
     'lifecycle_dirty_relations_insert','lifecycle_dirty_relations_update','lifecycle_dirty_relations_delete'))=12
