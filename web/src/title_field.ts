/**
 * The title a session edit sends: the session's own when the field still
 * holds what it was loaded with. A one-line input drops a stored title's line
 * breaks as it loads it, and that untouched text is not a new title to judge.
 */
export function draftTitle(typed: string, loaded: string, original: string): string {
  return typed === loaded ? original : typed;
}
