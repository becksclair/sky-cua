export type Params = Record<string, unknown>;
type NotificationListener = (params: unknown) => void;

/** Records every raw call and delivers notifications; subclasses script the replies. */
export abstract class RecordingBackend {
  readonly calls: Array<{ method: string; params: Params }> = [];
  private readonly listeners = new Map<string, Set<NotificationListener>>();

  onNotification(method: string, listener: NotificationListener): () => void {
    const listeners = this.listeners.get(method) ?? new Set<NotificationListener>();
    listeners.add(listener);
    this.listeners.set(method, listeners);
    return () => listeners.delete(listener);
  }

  emit(method: string, params: unknown): void {
    for (const listener of this.listeners.get(method) ?? []) listener(params);
  }

  async raw(method: string, params: Params = {}): Promise<unknown> {
    this.calls.push({ method, params });
    return this.reply(method, params);
  }

  protected abstract reply(method: string, params: Params): unknown;
}
