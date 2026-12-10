import type { Id } from "../data/types";

/** the navigable list or board the keyboard drives right now */
export interface ListController {
  move(delta: number): void;
  toggle(): void;
  open(): void;
  peek(): void;
  ids(): Id[];
}

let controller: ListController | null = null;

export function activeList(): ListController | null {
  return controller;
}

export function registerList(c: ListController): () => void {
  controller = c;
  return () => {
    if (controller === c) controller = null;
  };
}
