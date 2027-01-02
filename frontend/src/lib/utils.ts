import { clsx, type ClassValue } from "clsx"
import { extendTailwindMerge } from "tailwind-merge"

// The font sizes of our theme (globals.css). Unknown, `text-nav` would pass for
// a colour, and `text-nav text-text-muted` would lose its size.
const twMerge = extendTailwindMerge({
  extend: {
    theme: { text: ["display-lg", "display", "display-sm", "stat", "h1", "page", "h2", "h3", "nav"] },
  },
})

export function cn(...inputs: ClassValue[]) {
  return twMerge(clsx(inputs))
}
