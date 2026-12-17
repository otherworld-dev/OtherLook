// OtherLook Plus state shared by the UI: loaded once, kept current by the plus-changed event.

import * as api from "./api";
import type { PlusView } from "./types";

class PlusState {
  view = $state<PlusView | null>(null);
  private started = false;

  /** Plus features are unlocked. */
  get isPlus() {
    return this.view?.isPlus ?? false;
  }

  /** Loads the state and starts listening, once. */
  ensure() {
    if (this.started) return;
    this.started = true;
    void api.plusStatus().then((v) => (this.view = v)).catch((e) => console.warn("couldn't read Plus status:", e));
    void api.onPlusChanged((v) => (this.view = v));
  }

  async unlock(key: string) {
    this.view = await api.plusUnlock(key);
  }

  async refresh() {
    this.view = await api.plusRefresh();
  }

  async remove() {
    this.view = await api.plusRemove();
  }
}

export const plus = new PlusState();

/** Whether an error message is the "needs OtherLook Plus" refusal. */
export const needsPlus = (text: string) => text.startsWith("OtherLook Plus is needed");
