import type { Model } from "./config";

type Admission = "admitted" | "full" | "expired" | "cancelled" | "unavailable";

// One instance per serving allocation. Waiters from different models share arrival order.
export class Capacity {
  active = 0;
  available = true;
  private pending = new Set<() => void>();

  constructor(readonly limit: number) {}
  enqueue(wake: () => void) { this.pending.add(wake); }
  remove(wake: () => void) { this.pending.delete(wake); }
  wake() { for (const admit of this.pending) admit(); }
  disable() {
    this.available = false;
    this.wake();
  }
}

export class Slots {
  active = 0;
  readonly waiting = new Set<() => void>();
  constructor(private model: Model, readonly capacity = new Capacity(model.parallel)) {}

  private acquire() {
    if (this.active >= this.model.parallel || this.capacity.active >= this.capacity.limit) return false;
    this.active++;
    this.capacity.active++;
    return true;
  }

  async enter(signal: AbortSignal): Promise<Admission> {
    if (signal.aborted) return "cancelled";
    if (!this.capacity.available) return "unavailable";
    if (this.acquire()) return "admitted";
    if (this.waiting.size >= this.model.queue) return "full";
    return new Promise((resolve) => {
      const finish = (status: Admission) => {
        if (!this.waiting.delete(admit)) return;
        this.capacity.remove(admit);
        clearTimeout(timer);
        signal.removeEventListener("abort", cancel);
        resolve(status);
      };
      const cancel = () => finish("cancelled");
      const admit = () => {
        if (!this.capacity.available) finish("unavailable");
        else if (this.acquire()) finish("admitted");
      };
      const timer = setTimeout(() => finish("expired"), this.model.queueMs);
      this.waiting.add(admit);
      this.capacity.enqueue(admit);
      signal.addEventListener("abort", cancel, { once: true });
    });
  }

  leave() {
    this.active--;
    this.capacity.active--;
    this.capacity.wake();
  }
}
