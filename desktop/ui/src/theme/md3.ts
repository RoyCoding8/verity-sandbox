export type ThemeMode = "light" | "dark";

/**
 * Applies the active theme attribute and native color scheme to the target root element.
 * All MD3 and semantic CSS variables are defined statically in `md3-tokens.css`.
 */
export function applyMd3Theme(
  mode: ThemeMode,
  target: HTMLElement = document.documentElement
): void {
  target.dataset.theme = mode;
  target.style.colorScheme = mode;
}

/**
 * Detects the preferred color scheme when no explicit theme is stored,
 * defaulting to dark mode unless the system explicitly prefers light mode.
 */
export function detectPreferredTheme(): ThemeMode {
  if (
    typeof window !== "undefined" &&
    typeof window.matchMedia === "function" &&
    window.matchMedia("(prefers-color-scheme: light)").matches
  ) {
    return "light";
  }
  return "dark";
}
