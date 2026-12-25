// Runs `job` for every key, at most `limit` at a time across all calls, so one
// slow job never holds up the others. A key that is still running from an
// earlier call is skipped.
export class KeyedPool {
  private readonly running = new Set<string>();
  private readonly waiting: (() => void)[] = [];
  private free: number;

  constructor(limit: number) {
    this.free = limit;
  }

  // Resolves once every job this call started is done. A job that throws does
  // not stop the others.
  async run(keys: string[], job: (key: string) => Promise<void>): Promise<void> {
    const mine = keys.filter((k) => !this.running.has(k));
    for (const k of mine) this.running.add(k);
    await Promise.all(
      mine.map(async (key) => {
        await this.acquire();
        try {
          await job(key);
        } catch {
          // The job reports its own failure.
        } finally {
          this.running.delete(key);
          this.release();
        }
      }),
    );
  }

  private acquire(): Promise<void> {
    if (this.free > 0) {
      this.free--;
      return Promise.resolve();
    }
    return new Promise((resolve) => this.waiting.push(resolve));
  }

  private release(): void {
    const next = this.waiting.shift();
    if (next) next();
    else this.free++;
  }
}
