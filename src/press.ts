// A button that is taken away or moved while it is pressed gets no click. So what the
// page changes by itself waits until no button of the mouse is held.
export class Press {
  private held = false;
  private waiting = new Map<string, () => void>();

  down(): void {
    this.held = true;
  }

  // The click comes right after the release, so the changes wait for that too.
  up(): void {
    this.held = false;
    if (this.waiting.size) setTimeout(() => this.run());
  }

  // `what` is changed: of several changes to it only the last one is made.
  whenReleased(what: string, change: () => void): void {
    this.waiting.set(what, change);
    if (!this.held) this.run();
  }

  private run(): void {
    if (this.held) return;
    const changes = [...this.waiting.values()];
    this.waiting.clear();
    for (const change of changes) change();
  }
}
