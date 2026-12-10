---
"@scp-dev/spec": minor
"@scp-dev/core": minor
"@scp-dev/cli": patch
---

Objectives keep an item's identity in other trackers (SPEC 21.12). Every item and every record but a view takes `external`: per system an `id`, and optionally a `url`, `synced_version` and `synced_at`. An entity holds at most 16 systems, and ids are unique per space, system and kind. `ext_key` is the `key` entry. Writes through `obj_create`, `obj_update` and `obj_put` merge per system, and each change is an `external` event that notifies no one. The `external` filter field and `ext:<system>:<id>` in the text grammar find items by those ids. A space's `settings.mirrors` names, per system, whether it is enabled, its direction and the fields it owns. `ObjMirror` in `@scp-dev/core` and in the native engine is the interface a sync implements: `pull`, `push`, `map_in`, `map_out` and `resolve`. Both engines store the entries in a new `obj_external` table on SQLite, Turso and PostgreSQL. The issue detail in the objectives app lists them.
