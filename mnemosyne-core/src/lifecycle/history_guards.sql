-- The short source key is not unique. Check the full identity on both write paths.
CREATE TRIGGER lifecycle_key_insert BEFORE INSERT ON lifecycle_evidence
WHEN EXISTS(SELECT 1 FROM lifecycle_evidence
    WHERE substr(source_id,-12)=substr(NEW.source_id,-12)
    AND revision=NEW.revision AND kind=NEW.kind AND target_id=NEW.target_id
    AND source_id=NEW.source_id)
BEGIN SELECT RAISE(ABORT,'duplicate lifecycle evidence'); END;
CREATE TRIGGER lifecycle_key_update BEFORE UPDATE OF source_id,revision,kind,target_id ON lifecycle_evidence
WHEN EXISTS(SELECT 1 FROM lifecycle_evidence
    WHERE substr(source_id,-12)=substr(NEW.source_id,-12)
    AND revision=NEW.revision AND kind=NEW.kind AND target_id=NEW.target_id
    AND source_id=NEW.source_id AND rowid!=OLD.rowid)
BEGIN SELECT RAISE(ABORT,'duplicate lifecycle evidence'); END;
