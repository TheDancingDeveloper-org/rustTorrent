import React, { useEffect, useState } from "react";
import { settingLabel } from "./settingsRegistry";
import { RssAPI } from "../../http-api";
import { FormCheckbox } from "../forms/FormCheckbox";
import { SettingRow } from "../forms/SettingRow";
import { settingInputClass } from "../forms/settingRowStyles";

interface RSSTabProps {
  rssHistoryLimit: number | null;
  onRssHistoryLimitChange: (value: number | null) => void;
  combineDuplicateItems: boolean;
  onCombineDuplicateItemsChange: (value: boolean) => void;
}

export const RSSTab: React.FC<RSSTabProps> = ({
  rssHistoryLimit,
  onRssHistoryLimitChange,
  combineDuplicateItems,
  onCombineDuplicateItemsChange,
}) => {
  const [feedCount, setFeedCount] = useState<number | null>(null);
  const [ruleCount, setRuleCount] = useState<number | null>(null);
  const [itemCount, setItemCount] = useState<number | null>(null);

  useEffect(() => {
    RssAPI.getFeeds()
      .then((f) => setFeedCount(f.length))
      .catch(() => {});
    RssAPI.getRules()
      .then((r) => setRuleCount(r.length))
      .catch(() => {});
    RssAPI.getItems(undefined, 1)
      .then(() => RssAPI.getItems().then((items) => setItemCount(items.length)))
      .catch(() => {});
  }, []);

  const sectionCls = "pb-3 mb-3";

  return (
    <div className="py-2">
      {/* Stats section */}
      <div className={sectionCls}>
        <h3 className="text-xs font-semibold uppercase text-tertiary mb-2">
          RSS Status
        </h3>
        <div className="grid grid-cols-3 gap-3">
          <div className="text-center">
            <div className="text-lg font-semibold">{feedCount ?? "-"}</div>
            <div className="text-xs text-secondary">Feeds</div>
          </div>
          <div className="text-center">
            <div className="text-lg font-semibold">{ruleCount ?? "-"}</div>
            <div className="text-xs text-secondary">Rules</div>
          </div>
          <div className="text-center">
            <div className="text-lg font-semibold">{itemCount ?? "-"}</div>
            <div className="text-xs text-secondary">Items</div>
          </div>
        </div>
      </div>

      {/* Settings */}
      <div>
        <h3 className="text-xs font-semibold uppercase text-tertiary mb-2">
          Settings
        </h3>
        <SettingRow
          label={settingLabel("feed-history-limit")}
          htmlFor="feed_history_limit"
          setting="feed-history-limit"
          description="Maximum number of RSS feed items to keep in history (100–100000). Default: 500."
        >
          <input
            id="feed_history_limit"
            type="number"
            className={settingInputClass}
            value={rssHistoryLimit ?? ""}
            onChange={(e) => {
              const val = e.target.value;
              onRssHistoryLimitChange(val === "" ? null : Number(val));
            }}
            placeholder="500"
            min={100}
            max={100000}
          />
        </SettingRow>
        <div className="mt-3">
          <FormCheckbox
            checked={combineDuplicateItems}
            setting="combine-duplicate-items"
            name="combine_duplicate_items"
            help="When viewing all feeds, merge items from different feeds into one entry if their torrent or magnet info-hash matches."
            onChange={() =>
              onCombineDuplicateItemsChange(!combineDuplicateItems)
            }
          />
        </div>
      </div>
    </div>
  );
};
