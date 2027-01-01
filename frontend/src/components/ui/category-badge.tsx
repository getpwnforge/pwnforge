import { useTranslation } from "react-i18next";

import { Badge } from "@/components/ui/badge"
import type { AccentColor } from "@/lib/api/types"

type CategoryBadgeProps = {
  /** The slug of the category. One this build has no name for shows as it is. */
  category: string
  /** See `categoryColor`. Without one, no dot. */
  color?: AccentColor
}

export function CategoryBadge({ category, color }: Readonly<CategoryBadgeProps>) {
  const { t, i18n } = useTranslation("challenges")
  const key = `challenges:categories.${category}`
  return (
    <Badge variant="default" dot={color && `var(--color-ws-${color})`}>
      {i18n.exists(key) ? t(key) : category}
    </Badge>
  )
}
