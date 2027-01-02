export interface Hit { page: string; tier: string; status: string; how: string }
export interface Reference { page: string; kb: string; title: string; source: string }
export type AnswerState = "direct" | "related" | "none" | "";

export declare class Answer {
  readonly text: string;
  readonly isError: boolean;
  readonly fields: Record<string, string>;
  /** The receipt's memory verdict; "" if it does not report a recognized state. */
  readonly state: AnswerState;
  readonly hits: Hit[];
  /** Knowledge-base sources, in receipt order. They are not memory decisions. */
  readonly references: Reference[];
  /** The locked page or best live recall hit. A related hit is not a confirmed answer. */
  readonly page: string;
  /** The one-line hint from the receipt, or "" on refusal. */
  readonly how: string;
  /** The legacy refusal flag (`recall: none`), not a test for a direct answer. */
  readonly refused: boolean;
  readonly confidence: string;
  toString(): string;
}

export type Route = "search" | "evidence" | "preference" | "correction" | "memory" | "project" | "suggest" | "raw";

export declare class Lmemory {
  static local(options?: { vault?: string; python?: string; server?: string }): Lmemory;
  static remote(url: string, options?: { token?: string }): Lmemory;
  ask(query: string, options?: { route?: Route }): Promise<Answer>;
  status(): Promise<Answer>;
  note(text: string, options?: { kind?: "note" | "decision" | "correction" }): Promise<string>;
  tools(): Promise<string[]>;
  close(): Promise<void>;
}
