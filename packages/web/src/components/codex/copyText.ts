/**
 * Copy to the clipboard, and say whether it worked.
 *
 * The selection-based copy comes first: it is finished when it returns, while
 * the clipboard API is refused when the page loses focus before it is done,
 * as it does when the same click opens OpenAI's page.
 */
export async function copyText(text: string): Promise<boolean> {
  if (copySelection(text)) return true;
  try {
    await navigator.clipboard.writeText(text);
    return true;
  } catch {
    return false;
  }
}

function copySelection(text: string): boolean {
  if (typeof document.execCommand !== "function") return false;
  const active = document.activeElement;
  const field = document.createElement("textarea");
  field.value = text;
  field.readOnly = true;
  field.setAttribute("aria-hidden", "true");
  field.style.position = "fixed";
  field.style.top = "0";
  field.style.left = "-9999px";
  // iOS zooms to a focused field with smaller text.
  field.style.fontSize = "16px";
  document.body.appendChild(field);
  try {
    // Not every browser focuses a field when its text is selected, and only
    // a focused field's selection is copied.
    field.focus({ preventScroll: true });
    field.select();
    field.setSelectionRange(0, text.length);
    return document.execCommand("copy");
  } catch {
    return false;
  } finally {
    field.remove();
    if (active instanceof HTMLElement) active.focus({ preventScroll: true });
  }
}
