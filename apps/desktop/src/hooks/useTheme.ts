/** The theme showing now, and the way to change it: a change goes on the
 *  root at once (the stylesheet follows) and is kept on this machine. The
 *  window starts from what was kept — main.tsx put it on the root before
 *  the first draw. */
import { useEffect, useState } from "react";
import { applyTheme, readTheme, writeTheme, type Theme } from "../theme";

export function useTheme(): [Theme, (theme: Theme) => void] {
  const [theme, setThemeState] = useState<Theme>(readTheme);

  useEffect(() => {
    applyTheme(theme);
    writeTheme(theme);
  }, [theme]);

  return [theme, setThemeState];
}
