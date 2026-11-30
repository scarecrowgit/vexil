-- Local/dev only: the three roles from docs/design/09-operations.md §2.1.
-- Grants are applied by migrations/0001_init.sql, so these roles must exist before `vexil migrate`.
CREATE ROLE vexil_app     LOGIN PASSWORD 'vexil_app';
CREATE ROLE vexil_runtime LOGIN PASSWORD 'vexil_runtime';
