import { useTranslation } from "react-i18next";

import { HistoryTab } from "@/components/activity/HistoryTab";
import { FilesTab } from "@/components/files/FilesTab";
import { NotesTab } from "@/components/notes/NotesTab";
import { Tabs, TabsList, TabsPanel, TabsTab } from "@/components/ui/tabs";
import type { useChallengeRights } from "@/hooks/useChallengeRights";
import { useTabParam } from "@/hooks/useTabParam";
import type { ChallengeResponse } from "@/lib/api/types";

const TABS = ["notes", "files", "history"] as const;

type Props = Readonly<{
  slug: string;
  challenge: ChallengeResponse;
  rights: ReturnType<typeof useChallengeRights>;
}>;

/** What the members add to the challenge. The open tab is in the address. */
export function ChallengeTabs({ slug, challenge, rights }: Props) {
  const { t } = useTranslation(["challenges"]);
  const [tab, setTab] = useTabParam(TABS, "notes");
  const counts = { notes: challenge.note_count, files: challenge.attachment_count, history: null };
  const { addNote, addFile } = rights.challenge(challenge);
  const target = { slug, challenge: challenge.slug };

  return (
    <Tabs
      value={tab}
      onValueChange={(value: unknown) => {
        const next = TABS.find((known) => known === value);
        if (next) setTab(next);
      }}
      className="flex flex-col gap-4"
    >
      <TabsList variant="underline" className="w-full justify-start border-b border-border">
        {TABS.map((value) => (
          <TabsTab key={value} value={value} className="flex-none gap-1.5">
            {t(`challenges:detail.tabs.${value}`)}
            {counts[value] === null ? null : (
              <span className="text-xs font-normal tabular-nums text-text-muted">{counts[value]}</span>
            )}
          </TabsTab>
        ))}
      </TabsList>
      <TabsPanel value="notes">
        <NotesTab target={target} canAdd={addNote.allowed} noteRights={rights.note} />
      </TabsPanel>
      <TabsPanel value="files">
        <FilesTab target={target} canAdd={addFile.allowed} fileRights={rights.file} />
      </TabsPanel>
      <TabsPanel value="history">
        <HistoryTab target={target} />
      </TabsPanel>
    </Tabs>
  );
}
