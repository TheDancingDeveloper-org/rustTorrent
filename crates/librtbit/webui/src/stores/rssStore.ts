import { create } from "zustand";
import {
  RssFeedConfig,
  RssItem,
  RssNotificationTarget,
  RssRule,
  RssSeries,
} from "../api-types";

import { RssItemSortColumn } from "../helper/rssItemsSort";
import { SortToggleDirection } from "../helper/sortToggle";

export interface RssStore {
  feeds: RssFeedConfig[];
  setFeeds: (feeds: RssFeedConfig[]) => void;

  items: RssItem[];
  setItems: (items: RssItem[]) => void;

  rules: RssRule[];
  setRules: (rules: RssRule[]) => void;

  series: RssSeries[];
  setSeries: (series: RssSeries[]) => void;

  notifications: RssNotificationTarget[];
  setNotifications: (notifications: RssNotificationTarget[]) => void;

  selectedFeedFilter: string | null; // null = show all
  setSelectedFeedFilter: (feed: string | null) => void;

  itemsSortColumn: RssItemSortColumn;
  itemsSortDirection: SortToggleDirection;
  setItemsSort: (
    column: RssItemSortColumn,
    direction: SortToggleDirection,
  ) => void;

  searchQuery: string;
  setSearchQuery: (query: string) => void;

  loading: boolean;
  setLoading: (loading: boolean) => void;
}

export const useRssStore = create<RssStore>((set) => ({
  feeds: [],
  setFeeds: (feeds) => set({ feeds }),

  items: [],
  setItems: (items) => set({ items }),

  rules: [],
  setRules: (rules) => set({ rules }),

  series: [],
  setSeries: (series) => set({ series }),

  notifications: [],
  setNotifications: (notifications) => set({ notifications }),

  selectedFeedFilter: null,
  setSelectedFeedFilter: (feed) => set({ selectedFeedFilter: feed }),

  itemsSortColumn: "published",
  itemsSortDirection: "desc",
  setItemsSort: (column, direction) =>
    set({ itemsSortColumn: column, itemsSortDirection: direction }),

  searchQuery: "",
  setSearchQuery: (query) => set({ searchQuery: query }),

  loading: false,
  setLoading: (loading) => set({ loading }),
}));
