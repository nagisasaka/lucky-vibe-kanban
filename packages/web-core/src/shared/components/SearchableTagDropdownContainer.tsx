import {
  useState,
  useMemo,
  useCallback,
  useRef,
  useEffect,
  useLayoutEffect,
} from 'react';
import { VirtuosoHandle } from 'react-virtuoso';
import {
  isSystemTag,
  projectTagComparisonName,
} from '@vibe/ui/lib/issue-classification';
import type { Tag } from 'shared/remote-types';
import {
  SearchableTagDropdown,
  TAG_COLORS,
} from '@vibe/ui/components/SearchableTagDropdown';

interface SearchableTagDropdownContainerProps {
  tags: Tag[];
  selectedTagIds: string[];
  onTagToggle: (tagId: string) => void;
  onCreateTag: (data: { name: string; color: string }) => Promise<string>;
  onSelectCreatedTag: (tagId: string) => Promise<void>;
  trigger: React.ReactNode;
  disabled: boolean;
  contentClassName: string;
}

export function SearchableTagDropdownContainer({
  tags,
  selectedTagIds,
  onTagToggle,
  onCreateTag,
  onSelectCreatedTag,
  trigger,
  disabled,
  contentClassName,
}: SearchableTagDropdownContainerProps) {
  const [searchTerm, setSearchTerm] = useState('');
  const [highlightedIndex, setHighlightedIndex] = useState<number | null>(null);
  const [dropdownOpen, setDropdownOpen] = useState(false);
  const [isCreating, setIsCreating] = useState(false);
  const [colorIndex, setColorIndex] = useState(0);
  const [isSaving, setIsSaving] = useState(false);
  const [saveError, setSaveError] = useState<string | null>(null);
  const [confirmedTagId, setConfirmedTagId] = useState<string | null>(null);
  const saving = useRef(false);
  const mounted = useRef(false);
  const selectCreatedTag = useRef(onSelectCreatedTag);
  const virtuosoRef = useRef<VirtuosoHandle>(null);
  const colorPickerRef = useRef<HTMLDivElement>(null);

  useLayoutEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);

  useLayoutEffect(() => {
    selectCreatedTag.current = onSelectCreatedTag;
  }, [onSelectCreatedTag]);

  // Auto-focus color picker when entering create mode
  useEffect(() => {
    if (isCreating && colorPickerRef.current) {
      colorPickerRef.current.focus();
    }
  }, [isCreating]);

  // Derive newTagColor from colorIndex
  const newTagColor = TAG_COLORS[colorIndex];
  const comparisonName = projectTagComparisonName(searchTerm);

  // Filter tags based on search term
  const filteredTags = useMemo(() => {
    const editableTags = tags.filter((tag) => !isSystemTag(tag));
    if (!comparisonName) return editableTags;
    const query = comparisonName.toLowerCase();
    return editableTags.filter((tag) =>
      projectTagComparisonName(tag.name).toLowerCase().includes(query)
    );
  }, [tags, comparisonName]);

  const hasExactMatch = tags.some(
    (tag) => projectTagComparisonName(tag.name) === comparisonName
  );

  // Show create option when there's a search term and no exact match
  const showCreateOption =
    comparisonName.length > 0 &&
    !hasExactMatch &&
    !isSystemTag({ name: searchTerm });

  // Safe highlight index
  const safeHighlightedIndex = useMemo(() => {
    if (highlightedIndex === null) return null;
    if (highlightedIndex >= filteredTags.length) return null;
    return highlightedIndex;
  }, [highlightedIndex, filteredTags.length]);

  // Highlight create option when no tag is highlighted and create is available
  const createOptionHighlighted =
    safeHighlightedIndex === null && showCreateOption;

  const handleSearchTermChange = useCallback((value: string) => {
    setSearchTerm(value);
    setHighlightedIndex(null);
    setIsCreating(false);
  }, []);

  const moveHighlight = useCallback(
    (delta: 1 | -1) => {
      if (filteredTags.length === 0) return;
      const start = safeHighlightedIndex ?? -1;
      const next = (start + delta + filteredTags.length) % filteredTags.length;
      setHighlightedIndex(next);
      virtuosoRef.current?.scrollIntoView({ index: next, behavior: 'auto' });
    },
    [filteredTags, safeHighlightedIndex]
  );

  const attemptToggle = useCallback(() => {
    if (safeHighlightedIndex == null) return;
    const tag = filteredTags[safeHighlightedIndex];
    if (!tag) return;
    onTagToggle(tag.id);
  }, [safeHighlightedIndex, filteredTags, onTagToggle]);

  const handleConfirmCreate = useCallback(async () => {
    if (saving.current || !comparisonName) return;
    saving.current = true;
    setIsSaving(true);
    setSaveError(null);
    try {
      const tagId =
        confirmedTagId ??
        (await onCreateTag({
          name: searchTerm,
          color: newTagColor,
        }));
      if (!mounted.current) return;
      setConfirmedTagId(tagId);
      await selectCreatedTag.current(tagId);
      if (!mounted.current) return;
      setConfirmedTagId(null);
      setSearchTerm('');
      setIsCreating(false);
      setColorIndex(0);
    } catch (error) {
      if (mounted.current) {
        setSaveError(error instanceof Error ? error.message : String(error));
      }
    } finally {
      saving.current = false;
      if (mounted.current) setIsSaving(false);
    }
  }, [comparisonName, confirmedTagId, newTagColor, onCreateTag, searchTerm]);

  const handleCancelCreate = useCallback(() => {
    setIsCreating(false);
    setConfirmedTagId(null);
    setSaveError(null);
  }, []);

  const handleKeyDown = useCallback(
    (e: React.KeyboardEvent) => {
      if (isCreating) {
        if (saving.current) {
          e.preventDefault();
          e.stopPropagation();
          return;
        }
        // Color picker mode keyboard navigation
        switch (e.key) {
          case 'ArrowLeft':
            e.preventDefault();
            e.stopPropagation();
            if (!confirmedTagId) {
              setColorIndex(
                (prev) => (prev - 1 + TAG_COLORS.length) % TAG_COLORS.length
              );
            }
            return;
          case 'ArrowRight':
            e.preventDefault();
            e.stopPropagation();
            if (!confirmedTagId) {
              setColorIndex((prev) => (prev + 1) % TAG_COLORS.length);
            }
            return;
          case 'Enter':
            e.preventDefault();
            e.stopPropagation();
            void handleConfirmCreate();
            return;
          case 'Escape':
            e.preventDefault();
            e.stopPropagation();
            handleCancelCreate();
            return;
          default:
            e.stopPropagation();
            return;
        }
      }

      switch (e.key) {
        case 'ArrowDown':
          e.preventDefault();
          e.stopPropagation();
          moveHighlight(1);
          return;
        case 'ArrowUp':
          e.preventDefault();
          e.stopPropagation();
          moveHighlight(-1);
          return;
        case 'Enter':
          e.preventDefault();
          e.stopPropagation();
          if (safeHighlightedIndex !== null) {
            attemptToggle();
          } else if (showCreateOption) {
            setIsCreating(true);
          }
          return;
        case 'Escape':
          e.preventDefault();
          e.stopPropagation();
          setDropdownOpen(false);
          return;
        case 'Tab':
          return;
        default:
          e.stopPropagation();
      }
    },
    [
      isCreating,
      moveHighlight,
      safeHighlightedIndex,
      attemptToggle,
      showCreateOption,
      confirmedTagId,
      handleConfirmCreate,
      handleCancelCreate,
    ]
  );

  const handleOpenChange = useCallback(
    (next: boolean) => {
      if (saving.current) return;
      setDropdownOpen(next);
      if (!next) {
        setSearchTerm('');
        setHighlightedIndex(null);
        handleCancelCreate();
        setColorIndex(0);
      }
    },
    [handleCancelCreate]
  );

  const handleStartCreate = useCallback(() => {
    setIsCreating(true);
  }, []);

  const handleColorIndexChange = useCallback((index: number) => {
    setColorIndex(index);
  }, []);

  return (
    <SearchableTagDropdown
      filteredTags={filteredTags}
      selectedTagIds={selectedTagIds}
      onTagToggle={onTagToggle}
      trigger={trigger}
      searchTerm={searchTerm}
      onSearchTermChange={handleSearchTermChange}
      highlightedIndex={safeHighlightedIndex}
      onHighlightedIndexChange={setHighlightedIndex}
      open={dropdownOpen}
      onOpenChange={handleOpenChange}
      onKeyDown={handleKeyDown}
      virtuosoRef={virtuosoRef}
      showCreateOption={showCreateOption}
      createOptionHighlighted={createOptionHighlighted}
      isCreating={isCreating}
      isSaving={isSaving}
      isSelectingCreatedTag={confirmedTagId !== null}
      saveError={saveError}
      colorIndex={colorIndex}
      onColorIndexChange={handleColorIndexChange}
      onStartCreate={handleStartCreate}
      onConfirmCreate={handleConfirmCreate}
      onCancelCreate={handleCancelCreate}
      colorPickerRef={colorPickerRef}
      contentClassName={contentClassName}
      disabled={disabled}
    />
  );
}
