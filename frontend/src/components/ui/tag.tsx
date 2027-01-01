import * as React from "react"
import { Slot } from "radix-ui"
import { tagVariants, type TagVariants } from "@/components/ui/tag-variants"
import { cn } from "@/lib/utils"

type TagProps = React.ComponentProps<"span"> & TagVariants & { asChild?: boolean }

function Tag({ className, variant, asChild = false, ...props }: TagProps) {
  const Comp = asChild ? Slot.Root : "span"
  return (
    <Comp data-slot="tag" className={cn(tagVariants({ variant }), className)} {...props} />
  )
}

export { Tag }
