/**
 * Replaces the browser's own validation bubbles ("Please fill in this field") with messages written for each
 * field. Forms set `noValidate`; fields describe their problems via data attributes:
 *   data-missing   shown when a required field is empty
 *   data-mismatch  wrong format (e.g. an email without an @)
 *   data-short     shorter than minLength
 *   data-range     outside min/max
 *   data-step      not a whole step (e.g. a decimal where only whole numbers fit)
 *   data-pattern   doesn't match the pattern attribute
 *   data-bad       the browser couldn't make sense of what was typed (e.g. letters in a number field)
 * Returns the message for the first invalid field (and focuses it), or null when the form is fine.
 */
export function checkForm(e: React.FormEvent<HTMLFormElement>): string | null {
  e.preventDefault();
  const fields = Array.from(e.currentTarget.elements).filter(
    (el): el is HTMLInputElement | HTMLSelectElement | HTMLTextAreaElement =>
      el instanceof HTMLInputElement || el instanceof HTMLSelectElement || el instanceof HTMLTextAreaElement,
  );
  fields.forEach((el) => el.removeAttribute("aria-invalid"));
  for (const el of fields) {
    if (el.disabled || el.validity.valid) continue;
    el.setAttribute("aria-invalid", "true");
    el.addEventListener("input", () => el.removeAttribute("aria-invalid"), { once: true });
    el.focus();
    const v = el.validity;
    const d = el.dataset;
    return (
      (v.valueMissing && d.missing) ||
      (v.tooShort && d.short) ||
      ((v.rangeUnderflow || v.rangeOverflow) && d.range) ||
      (v.typeMismatch && (d.mismatch || "That doesn’t look like the right format. Give it another look.")) ||
      (v.patternMismatch && (d.pattern || d.mismatch || "That doesn’t match the format we expect. Give it another look.")) ||
      (v.stepMismatch && (d.step || "Use a whole number here. Decimals don’t fit this field.")) ||
      (v.badInput && (d.bad || "That doesn’t look like a number. Digits only, please.")) ||
      (v.tooLong && "That’s longer than this field allows. Trim it a little.") ||
      (v.valueMissing && "This one’s required. Fill it in to continue.") ||
      (v.tooShort && "That’s a little short. Add a few more characters.") ||
      ((v.rangeUnderflow || v.rangeOverflow) && "That number is outside the allowed range.") ||
      el.validationMessage
    );
  }
  return null;
}
