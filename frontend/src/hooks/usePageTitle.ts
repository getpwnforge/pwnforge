import { useEffect } from "react";

/** The title of the tab. Leaving the page gives back the one it found: that of the workspace around it. */
export const usePageTitle = (title: string) => {
  useEffect(() => {
    const previous = document.title;
    document.title = `${title} - PwnForge`;
    return () => {
      document.title = previous;
    };
  }, [title]);
}
