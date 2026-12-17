// In-browser mock of the Nextcloud commands in api-dav.ts. The parts live in
// mock-dav-people.ts (accounts, collections, contacts), mock-dav-tasks.ts and
// mock-dav-calendar.ts (events, invitations); each registers a handler here.

import type { DavEvent } from "./types-dav";

type Handler = (cmd: string, args: Record<string, any>) => unknown | Promise<unknown>;
const handlers: Handler[] = [];
const listeners = new Set<(e: DavEvent) => void>();

/** Handlers return this for a real `null` result (`undefined` means "not my command"). */
export const NULL = Symbol("null");

/** Each mock part registers a handler that returns `undefined` for commands it doesn't own. */
export function registerDavMock(h: Handler) {
  handlers.push(h);
}

export function emitDav(e: DavEvent) {
  for (const l of listeners) l(e);
}

export async function mockDavInvoke<T>(cmd: string, args: Record<string, unknown> = {}): Promise<T> {
  await import("./mock-dav-parts");
  for (const h of handlers) {
    try {
      const r = await h(cmd, args as Record<string, any>);
      if (r !== undefined) return (r === NULL ? null : r) as T;
    } catch (e) {
      throw typeof e === "string" ? e : e instanceof Error ? e.message : String(e);
    }
  }
  throw `mock: unknown command ${cmd}`;
}

export function mockDavListen(handler: (e: DavEvent) => void): () => void {
  listeners.add(handler);
  return () => listeners.delete(handler);
}
