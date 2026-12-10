import type { ObjItemFields } from "./obj-client"
import type { ObjEvent, ObjExternal, ObjItemView, ObjRecordType } from "./obj-types"

/** what a mirrored change is about: an item, or a record of a type (SPEC 21.12) */
export type ObjMirrorKind = "item" | Exclude<ObjRecordType, "view">

/** one change read from the external system */
export interface ObjMirrorChange<Ext = unknown> {
  kind: ObjMirrorKind
  /** the entry as SCP stores it under the mirror's system: the external id, and the version this change brings */
  external: ObjExternal
  /** the external record as the system holds it after the change */
  data: Ext
  /** true when the external system removed it */
  removed?: boolean
}

/** a page of external changes, and the cursor to pull from next */
export interface ObjMirrorPull<Ext = unknown> {
  changes: ObjMirrorChange<Ext>[]
  cursor: string | null
}

/** an external record in SCP's terms: the item fields the mirror maps, or a record's `obj_put` fields */
export interface ObjMirrorMapped {
  kind: ObjMirrorKind
  fields: ObjItemFields | Record<string, unknown>
}

/** what `push` did with an event: the entry the external side now has for its target, written back with the version it pushed */
export interface ObjMirrorPushed {
  kind: ObjMirrorKind
  /** the item or record id in SCP */
  target: string
  external: ObjExternal
  /** the item version pushed: a write-back passes it as `if_version`, so a change made meanwhile is pushed again, never lost */
  version?: number
}

/** a field both sides changed since the last sync */
export interface ObjMirrorConflict<Ext = unknown> {
  system: string
  /** the item as SCP has it now */
  item: ObjItemView
  /** the external change that met it */
  change: ObjMirrorChange<Ext>
  /** the fields both sides changed, with SCP's value and the external value mapped in */
  fields: { field: string; scp: unknown; external: unknown }[]
}

/** how a conflict ends: keep SCP's values, take the external ones, or write a merge */
export type ObjMirrorResolution = { take: "scp" } | { take: "external" } | { set: ObjItemFields }

/**
 * a mirror of one external tracker (SPEC 21.12). It keeps the link between SCP and the external system in the `external` entries under
 * its `system` name, and writes to SCP only through an objectives client, with `if_version` on items, like any other client.
 * A sync runner drives it: `pull` and `map_in` bring external changes in, `push` and `map_out` send SCP events out, and `resolve`
 * decides a field both sides changed. The space's `settings.mirrors[system]` says whether it runs, in which direction, and which
 * side owns each field.
 */
export interface ObjMirror<Ext = unknown> {
  /** the system name its entries live under: 1 to 32 of a-z, 0-9 and -, never `key` */
  readonly system: string
  /** the external changes after `since` (an opaque cursor this mirror wrote; null from the start), oldest first */
  pull(since: string | null): Promise<ObjMirrorPull<Ext>>
  /**
   * sends one SCP event to the external system. It answers the entry its target now has there, or null when the event is not one it
   * sends (another system's work, an `external` event, a field SCP does not own)
   */
  push(event: ObjEvent): Promise<ObjMirrorPushed | null>
  /** an external record as SCP fields */
  map_in(change: ObjMirrorChange<Ext>): ObjMirrorMapped
  /** an SCP item as the external system's record */
  map_out(item: ObjItemView & { body?: string }): Ext
  /** decides a field both sides changed since the last sync */
  resolve(conflict: ObjMirrorConflict<Ext>): ObjMirrorResolution | Promise<ObjMirrorResolution>
}
