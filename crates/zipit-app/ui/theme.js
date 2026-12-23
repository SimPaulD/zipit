// Runs before the page is drawn, so that it never appears in the wrong colours.
"use strict";

const systemDark = matchMedia("(prefers-color-scheme: dark)");
let theme = window.zipitTheme ?? "system";

/** The colours that belong to a choice. */
const coloursOf = (choice) => (choice !== "system" ? choice : systemDark.matches ? "dark" : "light");

function useTheme(choice) {
  theme = choice;
  document.documentElement.dataset.theme = coloursOf(choice);
}

useTheme(theme);
