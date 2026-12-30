import React, {
  useEffect,
  useId,
  useRef,
  useState,
  type ReactNode,
} from "react";
import { Modal } from "./Modal";
import { ModalBody } from "./ModalBody";
import { ModalFooter } from "./ModalFooter";
import { Button } from "../buttons/Button";
import { ErrorComponent } from "../ErrorComponent";
import { ErrorWithLabel } from "../../rtbit-web";
import { TabButton, TabList, TabPanel } from "../Tabs";
import { RestartRequiredBadge } from "../config/SettingNotes";
import type { SettingDefinition } from "../config/settingsRegistry";
import { matchSettings } from "../../helper/settingsSearch";
import { SettingRowsContext } from "../forms/settingRowStyles";

export interface ConfigTab {
  id: string;
  label: string;
  content: ReactNode;
}

// Something on one tab would be lost by leaving it: ask before switching to
// another tab, closing or saving.
export interface LeaveGuard {
  tabId: string;
  title: string;
  message: ReactNode;
  confirmText: string;
  // Called when the user leaves anyway, before the switch, close or save
  onLeave: () => void;
}

export interface TabbedConfigModalProps {
  isOpen: boolean;
  onClose?: () => void;
  title: string;
  tabs: ConfigTab[];
  // Individual settings to search by label; each one names the tab it lives on
  settings?: readonly SettingDefinition[];
  initialTab?: string;
  onSave: () => void | Promise<void>;
  onReset?: () => void;
  saveButtonText?: string;
  showResetButton?: boolean;
  isSaving?: boolean;
  error?: ErrorWithLabel | null;
  leaveGuard?: LeaveGuard | null;
}

export const TabbedConfigModal: React.FC<TabbedConfigModalProps> = ({
  isOpen,
  onClose,
  title,
  tabs,
  settings = [],
  initialTab,
  onSave,
  onReset,
  saveButtonText = "OK",
  showResetButton = false,
  isSaving = false,
  error,
  leaveGuard,
}) => {
  const [currentTab, setCurrentTab] = useState(initialTab || tabs[0]?.id);
  const [query, setQuery] = useState("");
  // Set by a search result; the field is focused once its tab is showing
  const [focusSettingId, setFocusSettingId] = useState<string | null>(null);
  // What the user was doing when the leave guard stopped them
  const [pendingLeave, setPendingLeave] = useState<{
    proceed: () => void;
  } | null>(null);
  const tabsRef = useRef<HTMLDivElement>(null);
  const tabIdPrefix = useId();
  const hasTabs = tabs.length > 1;

  const searching = query.trim() !== "";
  const matches = matchSettings(settings, tabs, query);
  const matchedTabIds = new Set<string>(matches.map((s) => s.tab));
  const visibleTabs = searching
    ? tabs.filter(
        // Searching must not hide the guarded tab either
        (tab) => matchedTabIds.has(tab.id) || tab.id === leaveGuard?.tabId,
      )
    : tabs;
  const activeTab = visibleTabs.some((tab) => tab.id === currentTab)
    ? currentTab
    : visibleTabs[0]?.id;

  const guarded = (proceed: () => void) => {
    if (leaveGuard) setPendingLeave({ proceed });
    else proceed();
  };

  const guardedTabChange = (tabId: string, proceed: () => void) => {
    if (tabId === leaveGuard?.tabId) proceed();
    else guarded(proceed);
  };

  const goBack = () => {
    setPendingLeave(null);
    if (leaveGuard) setCurrentTab(leaveGuard.tabId);
  };

  const leaveAnyway = () => {
    setPendingLeave(null);
    leaveGuard?.onLeave();
    pendingLeave?.proceed();
  };

  const requestClose = onClose && (() => guarded(onClose));

  const jumpTo = (setting: SettingDefinition) =>
    guardedTabChange(setting.tab, () => {
      setCurrentTab(setting.tab);
      setFocusSettingId(setting.id);
      setQuery("");
    });

  useEffect(() => {
    if (!focusSettingId) return;
    const field = tabsRef.current?.querySelector<HTMLElement>(
      `[data-setting-id="${focusSettingId}"]`,
    );
    setFocusSettingId(null);
    if (!field) return;
    field.scrollIntoView({ block: "center" });
    field.querySelector<HTMLElement>("input, select, textarea")?.focus();
  }, [focusSettingId]);

  return (
    <Modal
      isOpen={isOpen}
      onClose={requestClose}
      title={title}
      className="sm:my-4! sm:max-w-[min(80rem,calc(100vw-2rem))]"
    >
      <ModalBody>
        <ErrorComponent error={error ?? null} />
        {hasTabs && (
          <input
            type="search"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            placeholder="Search settings"
            aria-label="Search settings"
            className="w-full mb-3 px-2 py-1.5 rounded-md border border-divider bg-surface text-text focus-ring"
          />
        )}
        {searching && (
          <ul aria-label="Matching settings" className="mb-3 space-y-1">
            {matches.map((setting) => (
              <li key={setting.id}>
                <button
                  type="button"
                  onClick={() => jumpTo(setting)}
                  className="w-full text-left px-2 py-1 rounded hover:bg-surface cursor-pointer flex items-center gap-2 text-sm"
                >
                  <span className="text-primary">{setting.label}</span>
                  <span className="text-tertiary">
                    {tabs.find((t) => t.id === setting.tab)?.label}
                  </span>
                  {setting.restartRequired && <RestartRequiredBadge />}
                </button>
              </li>
            ))}
            {matches.length === 0 && (
              <li className="text-secondary text-sm px-2">
                No settings match "{query.trim()}".
              </li>
            )}
          </ul>
        )}
        {/* The panel has a fixed height and scrolls, so switching tabs never
            resizes the dialog. From md up the tabs are a sidebar beside it. */}
        <div className="flex flex-col gap-4 md:flex-row md:gap-6">
          {hasTabs && (
            <TabList
              className="md:w-52 md:shrink-0 md:max-h-[min(calc(100dvh-14rem),48rem)] md:pr-1"
              label={title}
              idPrefix={tabIdPrefix}
              orientation="responsive"
            >
              {visibleTabs.map((tab) => (
                <TabButton
                  key={tab.id}
                  id={tab.id}
                  label={tab.label}
                  active={tab.id === activeTab}
                  onClick={() =>
                    guardedTabChange(tab.id, () => setCurrentTab(tab.id))
                  }
                />
              ))}
            </TabList>
          )}
          <div
            ref={tabsRef}
            className="min-w-0 flex-1 h-[60vh] md:h-[min(calc(100dvh-14rem),48rem)] overflow-y-auto overscroll-contain pr-3"
          >
            <SettingRowsContext.Provider value={true}>
              {tabs.map((tab) =>
                hasTabs ? (
                  <TabPanel
                    key={tab.id}
                    id={tab.id}
                    idPrefix={tabIdPrefix}
                    active={tab.id === activeTab}
                  >
                    {tab.content}
                  </TabPanel>
                ) : (
                  <div key={tab.id}>{tab.content}</div>
                ),
              )}
            </SettingRowsContext.Provider>
          </div>
        </div>
      </ModalBody>
      <ModalFooter>
        {requestClose && (
          <Button variant="cancel" onClick={requestClose}>
            Cancel
          </Button>
        )}
        {showResetButton && onReset && (
          <Button variant="secondary" onClick={onReset}>
            Reset to defaults
          </Button>
        )}
        <Button
          variant="primary"
          onClick={() => guarded(onSave)}
          disabled={isSaving}
        >
          {saveButtonText}
        </Button>
      </ModalFooter>
      {leaveGuard && pendingLeave && (
        <Modal
          isOpen
          onClose={goBack}
          title={leaveGuard.title}
          className="border border-divider-strong"
        >
          <ModalBody>
            <p className="text-text break-words">{leaveGuard.message}</p>
          </ModalBody>
          <ModalFooter>
            <Button variant="cancel" onClick={goBack}>
              Go Back
            </Button>
            <Button variant="danger" onClick={leaveAnyway}>
              {leaveGuard.confirmText}
            </Button>
          </ModalFooter>
        </Modal>
      )}
    </Modal>
  );
};
