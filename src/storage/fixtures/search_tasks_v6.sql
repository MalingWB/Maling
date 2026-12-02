-- Historical v6 task search schema (before task_uuid, origin and generation indexes).
CREATE TABLE IF NOT EXISTS tasks (
    task_id      TEXT NOT NULL,
    task_path    TEXT NOT NULL PRIMARY KEY,
    title        TEXT NOT NULL DEFAULT '',
    description  TEXT NOT NULL DEFAULT '',
    requirement_text TEXT NOT NULL DEFAULT '',
    created_at   TEXT NOT NULL DEFAULT '',
    updated_at   TEXT NOT NULL DEFAULT ''
);

CREATE VIRTUAL TABLE IF NOT EXISTS tasks_fts
    USING fts5(
        title,
        description,
        requirement_text,
        content=tasks,
        content_rowid=rowid,
        tokenize='trigram'
    );

CREATE TRIGGER IF NOT EXISTS tasks_ai AFTER INSERT ON tasks BEGIN
    INSERT INTO tasks_fts(rowid, title, description, requirement_text)
    VALUES (new.rowid, new.title, new.description, new.requirement_text);
END;
CREATE TRIGGER IF NOT EXISTS tasks_ad AFTER DELETE ON tasks BEGIN
    INSERT INTO tasks_fts(tasks_fts, rowid, title, description, requirement_text)
    VALUES('delete', old.rowid, old.title, old.description, old.requirement_text);
END;
CREATE TRIGGER IF NOT EXISTS tasks_au
AFTER UPDATE OF title, description, requirement_text ON tasks BEGIN
    INSERT INTO tasks_fts(tasks_fts, rowid, title, description, requirement_text)
    VALUES('delete', old.rowid, old.title, old.description, old.requirement_text);
    INSERT INTO tasks_fts(rowid, title, description, requirement_text)
    VALUES (new.rowid, new.title, new.description, new.requirement_text);
END;
PRAGMA user_version = 6;
