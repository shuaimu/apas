"use client";

import { RotateCcw } from "lucide-react";
import { useStore, type CreationOperation, type MachineWithProjects } from "@/lib/store";
import { CODEX_INSTANCES_CAPABILITY } from "@/lib/codexInstances";
import { isMachineBehind, type ReleaseVersion } from "@/lib/daemonVersion";
import { CodexInstancesPanel } from "@/components/codex/CodexInstancesPanel";
import { OverviewEmpty, OverviewSection, overviewButton, overviewCard } from "@/components/overview/OverviewElements";
import { MachineCard } from "./MachineCard";
import { DeepseekKeyList } from "./DeepseekKeyList";
import type { ConfirmRequest } from "./ConfirmDialog";

function versionText(version: ReleaseVersion | null): string | null {
  if (!version) return null;
  return `${String(version.year).padStart(2, "0")}.${String(version.month).padStart(2, "0")}.${version.build}`;
}

export function MachinesView({
  machines,
  sharedView,
  latestVersion,
  connected,
  pendingInstances,
  registrationTarget,
  stoppedOpen,
  onToggleStopped,
  canRebootAll,
  onReboot,
  onRebootAll,
  openStateSupported,
  projectMachines,
  onOpen,
  onClose,
  setMachineDeepseekConfig,
  requestConfirm,
}: {
  machines: MachineWithProjects[];
  sharedView: boolean;
  latestVersion: ReleaseVersion | null;
  connected: boolean;
  pendingInstances: Record<string, CreationOperation>;
  registrationTarget: { machineId: string; projectId: string } | null;
  stoppedOpen: (machineId: string) => boolean;
  onToggleStopped: (machineId: string) => void;
  canRebootAll: boolean;
  onReboot: (target: { id: string; hostname: string; behind: boolean }) => void;
  onRebootAll: () => void;
  /** The server records open states (`openStateNegotiated`). */
  openStateSupported: boolean;
  /** Every machine this viewer lists, also outside the selected cluster:
   *  another machine that lists the same project says what it does. */
  projectMachines: MachineWithProjects[];
  /** Open or close the whole project, naming the machine whose entry was
   *  used. Each returns whether the request was sent. */
  onOpen: (machineId: string, projectId: string) => boolean;
  onClose: (machineId: string, projectId: string) => boolean;
  setMachineDeepseekConfig: (machineId: string, apiKey?: string, clearApiKey?: boolean) => boolean;
  requestConfirm: (request: ConfirmRequest) => void;
}) {
  // The page passes the machines already in their order (`sortMachines`).
  const sorted = machines;
  const latest = versionText(latestVersion);
  const codexLoginsSupported = useStore((state) => state.negotiatedCapabilities.has(CODEX_INSTANCES_CAPABILITY));

  const reported = machines.filter((entry) => typeof entry.daemonConnected === "boolean");
  const connectedCount = machines.filter((entry) => entry.daemonConnected === true).length;
  const behindCount = machines.filter((entry) => isMachineBehind(entry.machine.daemonVersion, latestVersion)).length;
  const parts = [
    sharedView ? "Machines the owner shares with you." : "",
    reported.length > 0 ? `${connectedCount} of ${machines.length} connected.` : "",
    !sharedView && behindCount > 0 ? `${behindCount} ${behindCount === 1 ? "needs" : "need"} an update.` : "",
  ].filter(Boolean);

  const pendingFor = (machineId: string) => Object.values(pendingInstances)
    .filter((pending) => pending.machineId === machineId && pending.status !== "registered");

  return (
    <>
      <OverviewSection
        title="Machines"
        description={parts.length > 0 ? parts.join(" ") : undefined}
        aside={canRebootAll ? (
          <button type="button" onClick={onRebootAll} className={overviewButton}>
            <RotateCcw className="h-3.5 w-3.5" aria-hidden="true" /> Reboot all daemons
          </button>
        ) : undefined}
      >
        {sorted.length === 0 ? (
          <OverviewEmpty>
            No machines reported yet. Start <code className="font-mono">apas daemon</code> on a machine first.
          </OverviewEmpty>
        ) : (
          <div className="flex flex-col gap-3">
            {sorted.map((entry) => {
              const behind = isMachineBehind(entry.machine.daemonVersion, latestVersion);
              const id = entry.machine.machineId;
              return (
                <MachineCard
                  key={id}
                  entry={entry}
                  behind={behind}
                  latestVersion={latest}
                  showReboot={!sharedView && entry.clusterAccess !== "member"}
                  connected={connected}
                  pending={pendingFor(id)}
                  stoppedOpen={stoppedOpen(id)}
                  onToggleStopped={() => onToggleStopped(id)}
                  registrationProjectId={registrationTarget?.machineId === id ? registrationTarget.projectId : undefined}
                  onReboot={() => onReboot({ id, hostname: entry.machine.hostname, behind })}
                  openStateSupported={openStateSupported}
                  projectMachines={projectMachines}
                  requestConfirm={requestConfirm}
                  onOpen={(projectId) => onOpen(id, projectId)}
                  onClose={(projectId) => onClose(id, projectId)}
                />
              );
            })}
          </div>
        )}
      </OverviewSection>
      {/* Also in a shared cluster: its machines take a member's own logins. */}
      {codexLoginsSupported && sorted.length > 0 && (
        <OverviewSection
          title="Codex logins"
          description="Further Codex logins kept on a machine, beside its own. A new Codex tab there can start on any of them."
        >
          <div className={`${overviewCard} divide-y divide-gray-100 dark:divide-gray-700/60`}>
            {sorted.map(({ machine }) => (
              <div key={machine.machineId} role="group" aria-label={`Codex logins of ${machine.hostname}`} className="px-4 py-3">
                <h3 className="mb-1 break-all text-sm font-medium text-gray-900 dark:text-gray-100">{machine.hostname}</h3>
                <CodexInstancesPanel machineId={machine.machineId} hostname={machine.hostname} />
              </div>
            ))}
          </div>
        </OverviewSection>
      )}
      {!sharedView && sorted.length > 0 && (
        <DeepseekKeyList
          machines={sorted}
          connected={connected}
          setMachineDeepseekConfig={setMachineDeepseekConfig}
          requestConfirm={requestConfirm}
        />
      )}
    </>
  );
}
