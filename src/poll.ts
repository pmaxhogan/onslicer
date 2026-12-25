// Runs a check every `intervalMs` while the window is focused. A check that
// comes due while the window is unfocused is skipped; the next focus then
// checks at once and restarts the interval from that moment.
//
// A check resolves to whether it found something new. After a run of quiet
// (or failed) checks the interval stretches, see `quietFactor`; a check that
// finds something, or `wake()`, brings it back.

// How many intervals to wait after `quiet` checks in a row without news.
export function quietFactor(quiet: number): number {
  if (quiet < 15) return 1;
  return quiet < 30 ? 2 : 3;
}

export interface PollClock {
  now(): number;
  setTimeout(fn: () => void, ms: number): unknown;
  clearTimeout(handle: unknown): void;
}

const systemClock: PollClock = {
  now: () => Date.now(),
  setTimeout: (fn, ms) => setTimeout(fn, ms),
  clearTimeout: (handle) => clearTimeout(handle as ReturnType<typeof setTimeout>),
};

export class FocusPoller {
  private last = Number.NEGATIVE_INFINITY;
  private timer: unknown = null;
  private running = false;
  private started = false;
  private quiet = 0;

  constructor(
    private readonly check: () => Promise<boolean>,
    private intervalMs: number,
    private focused: boolean,
    private readonly clock: PollClock = systemClock,
  ) {}

  // The first check runs right away when focused, else on the next focus.
  start(): void {
    if (this.started) return;
    this.started = true;
    if (this.focused) this.tick();
  }

  setFocused(focused: boolean): void {
    if (focused === this.focused) return;
    this.focused = focused;
    if (!this.started) return;
    if (!focused) {
      this.cancel();
      return;
    }
    this.resume();
  }

  // A new pace (the sign-in mode changed) counts from the last check.
  setInterval(ms: number): void {
    if (ms === this.intervalMs) return;
    this.intervalMs = ms;
    if (this.started && this.focused) this.resume();
  }

  // The user is back: forget the quiet run, and check now if one interval
  // has passed since the last check.
  wake(): void {
    this.quiet = 0;
    if (this.started && this.focused) this.resume();
  }

  private resume(): void {
    const wait = this.last + this.intervalMs * quietFactor(this.quiet) - this.clock.now();
    if (wait <= 0) this.tick();
    else this.schedule(wait);
  }

  private tick(): void {
    this.last = this.clock.now();
    this.schedule(this.intervalMs * quietFactor(this.quiet));
    // A slow check is never doubled up; the next one waits for its slot.
    if (this.running) return;
    this.running = true;
    this.check()
      .catch(() => false)
      .then((news) => {
        this.running = false;
        const before = quietFactor(this.quiet);
        this.quiet = news ? 0 : this.quiet + 1;
        // The next check was scheduled before this one's answer was known.
        if (quietFactor(this.quiet) !== before && this.focused) this.resume();
      });
  }

  private schedule(ms: number): void {
    this.cancel();
    this.timer = this.clock.setTimeout(() => {
      this.timer = null;
      if (this.focused) this.tick();
    }, ms);
  }

  private cancel(): void {
    if (this.timer === null) return;
    this.clock.clearTimeout(this.timer);
    this.timer = null;
  }
}
