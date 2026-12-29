import { loadViewPref, saveViewPref } from "./viewPrefs";

const PREF_KEY = "darkMode";

const systemPrefersDark = window.matchMedia("(prefers-color-scheme: dark)");

function isBooleanOrNull(value: unknown): value is boolean | null {
  return value === null || typeof value === "boolean";
}

function readStoredDarkMode(): boolean | null {
  return loadViewPref(PREF_KEY, null, isBooleanOrNull);
}

let darkMode = readStoredDarkMode() ?? systemPrefersDark.matches;

function applyDarkMode(value: boolean): boolean {
  darkMode = value;
  document.body.classList.toggle("dark", darkMode);
  return darkMode;
}

systemPrefersDark.addEventListener("change", (event) => {
  if (readStoredDarkMode() === null) {
    applyDarkMode(event.matches);
  }
});

export const DarkMode = {
  isDark: () => darkMode,
  setDark: (value: boolean) => {
    saveViewPref(PREF_KEY, value);
    return applyDarkMode(value);
  },
  toggle: () => {
    DarkMode.setDark(!darkMode);
  },
};

applyDarkMode(darkMode);
