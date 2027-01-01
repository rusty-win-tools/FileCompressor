using System.Text.Json;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Windows.ApplicationModel.DataTransfer;
using Windows.Storage;
using Windows.Storage.Pickers;
using Windows.System;

namespace RustyPreview;

public sealed partial class MainWindow
{
    private readonly List<string> inputs = [];
    private readonly List<(ScrollViewer Body, StackPanel Activity, ProgressBar Bar, TextBlock Status)> compressionPages = [];
    private readonly ListView sources = new() { MaxHeight = 250, SelectionMode = ListViewSelectionMode.Extended };
    private readonly ComboBox layout = new() { Header = "Archive paths", Items = { "Keep folders", "Files only" }, SelectedIndex = 0 };
    private readonly TextBlock selection = new();
    private readonly Border sourceSummary = new();
    private readonly Border sourceActions = new();
    private readonly Border sourceList = new();
    private Button? createAction;
    private Button? previewAction;
    private readonly StackPanel review = new() { Spacing = 12, Visibility = Visibility.Collapsed };
    private readonly StackPanel noPreview = new() { Spacing = 8 };
    private readonly TextBlock summary = new() { TextWrapping = TextWrapping.Wrap };
    private readonly TextBlock range = new() { TextWrapping = TextWrapping.Wrap, VerticalAlignment = VerticalAlignment.Center };
    private readonly TextBox query = new() { PlaceholderText = "Search archive paths" };
    private readonly ComboBox sort = new() { Items = { "Path A–Z", "Largest first", "Newest first" }, SelectedIndex = 0 };
    private readonly CheckBox filesOnly = new() { Content = "Hide folder entries" };
    private readonly ListView paths = new() { MaxHeight = 330, IsItemClickEnabled = true };
    private readonly Border pathHeader = new();
    private readonly Border noMatches = new();
    private readonly Button previous = new();
    private readonly Button nextPage = new();
    private readonly List<(string Name, string Source, string Modified)> pageEntries = [];
    private readonly TextBlock pathDetail = SelectableText();
    private readonly StackPanel entryDetails = new() { Spacing = 8 };
    private readonly TextBlock directory = SelectableText();
    private readonly ComboBox format = new() { Header = "Format", Items = { "ZIP", "TAR.GZ" }, SelectedIndex = 0 };
    private readonly Slider level = new() { Header = "Compression level", Minimum = 1, Maximum = 9, StepFrequency = 1, Value = 6 };
    private readonly TextBox archiveName = new() { Header = "Archive name", Text = "Archive", MaxLength = 255 };
    private readonly StackPanel saved = new() { Spacing = 8, Visibility = Visibility.Collapsed };
    private readonly Border report = new();
    private readonly TextBlock outputPath = SelectableText();
    private int first, matches, browseRequest;
    private ulong revision;
    private bool busy;
    private TaskCompletionSource? activeJob;
    private bool cancelling;
    private string filter = "";

    private static TextBlock SelectableText() => new()
    {
        IsTextSelectionEnabled = true, TextWrapping = TextWrapping.Wrap, VerticalAlignment = VerticalAlignment.Center
    };

    private static string Bytes(ulong bytes)
    {
        string[] units = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
        double value = bytes;
        int unit = 0;
        while (value >= 1024 && unit < units.Length - 1) { value /= 1024; unit++; }
        return unit == 0 ? $"{bytes:N0} B" : $"{value:N2} {units[unit]}";
    }

    private static Grid Beside(FrameworkElement left, FrameworkElement right)
    {
        var grid = new Grid { ColumnSpacing = 12 };
        grid.ColumnDefinitions.Add(new ColumnDefinition());
        grid.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
        Grid.SetColumn(right, 1);
        grid.Children.Add(left);
        grid.Children.Add(right);
        return grid;
    }

    private static TextBlock Hint(string text)
    {
        var note = Caption(text);
        note.TextWrapping = TextWrapping.Wrap;
        note.TextTrimming = TextTrimming.None;
        return note;
    }

    private Grid CompressionPage(params FrameworkElement[] sections)
    {
        var body = new StackPanel { Spacing = 12, Padding = new(0, 0, 6, 4) };
        foreach (var section in sections) body.Children.Add(section);
        var scroll = new ScrollViewer { Content = body, HorizontalScrollMode = ScrollMode.Disabled };
        var index = compressionPages.Count;
        scroll.SizeChanged += (_, args) =>
        {
            if (index == 0) sources.MaxHeight = Math.Clamp(args.NewSize.Height - 375, 180, 620);
            if (index == 1) paths.MaxHeight = Math.Clamp(args.NewSize.Height - 295, 205, 760);
        };
        var bar = new ProgressBar();
        var status = Hint("");
        status.MaxLines = 2;
        status.TextTrimming = TextTrimming.CharacterEllipsis;
        status.VerticalAlignment = VerticalAlignment.Center;
        var cancel = ActionButton("Cancel", CancelCompression);
        var activity = new StackPanel
        {
            Spacing = 6, Visibility = Visibility.Collapsed,
            Children = { Beside(status, cancel), bar }
        };
        compressionPages.Add((scroll, activity, bar, status));
        var page = new Grid { RowSpacing = 8 };
        page.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });
        page.RowDefinitions.Add(new RowDefinition());
        Grid.SetRow(scroll, 1);
        page.Children.Add(activity);
        page.Children.Add(scroll);
        return page;
    }

    private async Task Exclusive(Func<Task> work)
    {
        if (busy) return;
        busy = true;
        foreach (var page in compressionPages) page.Body.IsEnabled = false;
        try { await work(); }
        finally
        {
            busy = false;
            foreach (var page in compressionPages)
            {
                page.Body.IsEnabled = true;
                page.Bar.IsIndeterminate = false;
                page.Activity.Visibility = Visibility.Collapsed;
            }
        }
    }

    private async Task CancelCompression()
    {
        if (activeJob == null || cancelling) return;
        cancelling = true;
        await CallAsync(new { op = "cancel" });
        Notify("Cancellation requested. Waiting for cleanup.");
    }

    private async Task<JsonElement> RunCompressionTask(object request)
    {
        var completion = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        activeJob = completion;
        cancelling = false;
        var started = System.Diagnostics.Stopwatch.StartNew();
        foreach (var page in compressionPages)
        {
            page.Activity.Visibility = Visibility.Visible;
            page.Bar.IsIndeterminate = true;
            page.Status.Text = "Checking source paths…";
        }
        try
        {
            await CallAsync(request);
            while (true)
            {
                var reply = await CallAsync(new { op = "status" });
                if (!reply.GetProperty("running").GetBoolean()) return reply;
                var percent = reply.GetProperty("percent");
                foreach (var page in compressionPages)
                {
                    page.Bar.IsIndeterminate = percent.ValueKind != JsonValueKind.Number;
                    if (!page.Bar.IsIndeterminate) page.Bar.Value = Math.Clamp(percent.GetDouble(), 0, 100);
                    var phase = cancelling ? "Cancelling…" : reply.GetProperty("phase").GetString();
                    page.Status.Text = $"{phase}  ·  {started.Elapsed.TotalSeconds:N0} s  ·  {reply.GetProperty("count").GetInt32():N0} items  ·  "
                        + $"{Bytes(reply.GetProperty("bytes").GetUInt64())}  ·  {reply.GetProperty("item").GetString()}";
                }
                await Task.Delay(150);
            }
        }
        finally
        {
            activeJob = null;
            completion.TrySetResult();
        }
    }

    private void InvalidatePreview()
    {
        browseRequest++;
        revision = 0;
        noPreview.Visibility = Visibility.Visible;
        review.Visibility = saved.Visibility = Visibility.Collapsed;
        paths.Items.Clear();
        pageEntries.Clear();
        if (createAction != null) createAction.IsEnabled = false;
        if (previewAction != null) previewAction.IsEnabled = inputs.Count > 0;
        selection.Text = inputs.Count == 0 ? "Sources" : $"Sources · {inputs.Count:N0}";
        sourceActions.Visibility = sourceList.Visibility = ShowIf(inputs.Count > 0);
        sourceSummary.Child = inputs.Count == 0
            ? RustyUi.Empty("\uE8B7", "Drop files or folders here",
                "Use Ctrl+O for files or Ctrl+Shift+O for folders.")
            : Hint("Refresh the sources to check the archive paths.");
    }

    private void UpdateInputs(IEnumerable<string> next)
    {
        inputs.Clear();
        inputs.AddRange(next);
        sources.Items.Clear();
        foreach (var path in inputs)
        {
            var remove = new MenuFlyoutItem { Text = "Remove from selection" };
            remove.Click += async (_, _) => await GuardAsync(() => RemoveSources([path]));
            var name = Path.GetFileName(Path.TrimEndingDirectorySeparator(path));
            var item = new ListViewItem
            {
                Tag = path, Style = StyleFor("ResultItem"), Padding = new(8, 5, 8, 5),
                Content = RustyUi.Cells((RustyUi.Cell(name.Length > 0 ? name : path), 1.2),
                    (RustyUi.Cell(Path.GetDirectoryName(path) ?? "—", muted: true), 1.8)),
                ContextFlyout = new MenuFlyout { Items = { CopyItem("Copy source path", path), remove } }
            };
            ToolTipService.SetToolTip(item, path);
            AutomationProperties.SetName(item, path);
            sources.Items.Add(item);
        }
        sources.SelectedIndex = inputs.Count - 1;
        if (inputs.Count == 0)
        {
            directory.Text = "";
            archiveName.Text = "Archive";
        }
        else if (directory.Text.Length == 0) directory.Text = Path.GetDirectoryName(inputs[0]) ?? "";
        InvalidatePreview();
    }

    private MenuFlyoutItem CopyItem(string label, string path)
    {
        var item = new MenuFlyoutItem { Text = label };
        item.Click += async (_, _) => await GuardAsync(() => CopyPath(path));
        return item;
    }

    private async Task AddSources(string[] pathsToAdd)
    {
        if (busy) { Notify("Finish the current operation before adding sources."); return; }
        var next = inputs.Concat(pathsToAdd).Distinct(StringComparer.OrdinalIgnoreCase).ToArray();
        if (next.Length > 2048) throw new InvalidOperationException("Select up to 2,048 sources.");
        if (next.Length == inputs.Count) { Notify("No new local paths were selected."); return; }
        await Exclusive(async () =>
        {
            var data = await RunCompressionTask(new { op = "scan", roots = next, flat = layout.SelectedIndex == 1 });
            UpdateInputs(next);
            await LoadPlan(data);
            GoTo(0);
        });
    }

    private async Task RemoveSources(string[] removed)
    {
        if (busy) return;
        if (removed.Length == 0) { Notify("Select one or more sources to remove."); return; }
        var remaining = inputs.Except(removed, StringComparer.OrdinalIgnoreCase).ToArray();
        UpdateInputs(remaining);
        if (remaining.Length > 0) await Scan(false);
    }

    private async Task AddFiles()
    {
        var picker = new FileOpenPicker();
        WinRT.Interop.InitializeWithWindow.Initialize(picker, Hwnd);
        picker.FileTypeFilter.Add("*");
        var files = await picker.PickMultipleFilesAsync();
        if (files.Count > 0) await AddSources(files.Select(f => f.Path).ToArray());
    }

    private async Task AddFolders()
    {
        var picker = new Microsoft.Windows.Storage.Pickers.FolderPicker(AppWindow.Id);
        var folders = await picker.PickMultipleFoldersAsync();
        if (folders.Count > 0) await AddSources(folders.Select(folder => folder.Path).ToArray());
    }

    private Task Scan(bool show = true) => Exclusive(async () =>
    {
        if (inputs.Count == 0) { Notify("Choose files or folders first."); return; }
        InvalidatePreview();
        var data = await RunCompressionTask(new { op = "scan", roots = inputs.ToArray(), flat = layout.SelectedIndex == 1 });
        await LoadPlan(data);
        if (show) GoTo(1);
    });

    private async Task LoadPlan(JsonElement data)
    {
        revision = data.GetProperty("revision").GetUInt64();
        var files = data.GetProperty("files").GetInt32();
        var folders = data.GetProperty("folders").GetInt32();
        var size = Bytes(data.GetProperty("bytes").GetUInt64());
        summary.Text = $"{files:N0} files  ·  {folders:N0} folders  ·  {size}  ·  {layout.SelectedItem}";
        sourceSummary.Child = RustyUi.Tiles(new[]
        {
            RustyUi.Metric("Files", $"{files:N0}"), RustyUi.Metric("Folders", $"{folders:N0}"),
            RustyUi.Metric("Input size", size)
        }, 130, 3);
        query.Text = "";
        await Browse(0, "");
        noPreview.Visibility = Visibility.Collapsed;
        review.Visibility = Visibility.Visible;
        if (createAction != null) createAction.IsEnabled = true;
    }

    private static Grid PathColumns(FrameworkElement path, string modified, string size, bool header = false) =>
        RustyUi.Cells((path, 3.5), (RustyUi.Cell(modified, muted: true), 2), (RustyUi.Cell(size, numeric: true, muted: header), 1.15));

    private async Task Browse(int offset, string search)
    {
        int request = ++browseRequest;
        var order = sort.SelectedIndex switch { 1 => "largest", 2 => "modified", _ => "path" };
        var data = await CallAsync(new { op = "browse", revision, query = search, offset, order, files = filesOnly.IsChecked == true });
        if (request != browseRequest) return;
        first = offset;
        filter = search;
        matches = data.GetProperty("matches").GetInt32();
        paths.Items.Clear();
        pageEntries.Clear();
        entryDetails.Visibility = Visibility.Collapsed;
        paths.Visibility = pathHeader.Visibility = ShowIf(matches != 0);
        noMatches.Visibility = ShowIf(matches == 0);
        previous.Visibility = nextPage.Visibility = ShowIf(matches > 100);
        previous.IsEnabled = first > 0;
        nextPage.IsEnabled = first + 100 < matches;
        foreach (var entry in data.GetProperty("rows").EnumerateArray())
        {
            var name = entry.GetProperty("name").GetString() ?? "";
            var source = entry.GetProperty("source").GetString() ?? "";
            var modified = entry.GetProperty("modified").GetString() ?? "Date unavailable";
            pageEntries.Add((name, source, modified));
            var folder = entry.GetProperty("folder").GetBoolean();
            var icon = new FontIcon { Glyph = folder ? "\uE8B7" : "\uE8A5", FontSize = 16 };
            var path = Row(icon, RustyUi.Cell(name), new Grid());
            var size = folder ? "Folder" : Bytes(entry.GetProperty("size").GetUInt64());
            var row = new ListViewItem
            {
                Content = PathColumns(path, modified, size), Style = StyleFor("ResultItem"), Padding = new(8, 4, 8, 4),
                ContextFlyout = new MenuFlyout { Items = { CopyItem("Copy archive path", name), CopyItem("Copy source path", source) } }
            };
            ToolTipService.SetToolTip(row, $"{name}\n{source}\n{modified} · {size}");
            AutomationProperties.SetName(row, $"{name}, {size}, {modified}, source: {source}");
            paths.Items.Add(row);
        }
        range.Text = matches == 0 ? "0 matches" : $"{first + 1:N0}–{first + paths.Items.Count:N0} of {matches:N0}  ·  {Bytes(data.GetProperty("bytes").GetUInt64())}";
    }

    private Task CopyPath(string? text)
    {
        if (string.IsNullOrEmpty(text)) { Notify("Select a path first."); return Task.CompletedTask; }
        var data = new DataPackage();
        data.SetText(text);
        bool copied = Clipboard.SetContentWithOptions(data, new ClipboardContentOptions { IsAllowedInHistory = false, IsRoamable = false });
        Notify(copied ? "Path copied." : "Clipboard is busy.", copied ? InfoBarSeverity.Success : InfoBarSeverity.Warning);
        return Task.CompletedTask;
    }

    private Task CreateArchive() => Exclusive(async () =>
    {
        if (revision == 0) { Notify("Preview the selected paths before creating an archive."); return; }
        var levelNumber = (int)level.Value;
        var plan = await CallAsync(new
        {
            op = "review", revision, directory = directory.Text, name = archiveName.Text,
            tar = format.SelectedIndex == 1, level = levelNumber
        });
        string detail = $"{summary.Text}\n{format.SelectedItem}  ·  Level {levelNumber}\n\n{plan.GetProperty("path").GetString()}\n\n"
            + "All previewed entries, including any hidden by search, will be packed and verified. No existing file will be replaced.";
        if (!await ConfirmAsync("Create this archive?", detail, "Create and verify"))
        {
            await CallAsync(new { op = "cancel" });
            return;
        }
        saved.Visibility = Visibility.Collapsed;
        var result = await RunCompressionTask(new { op = "create", token = plan.GetProperty("token").GetUInt64() });
        var input = result.GetProperty("input").GetUInt64();
        var output = result.GetProperty("output").GetUInt64();
        var change = input == 0 ? "Archive overhead" : input == output ? "Same size"
            : $"{Math.Abs((double)output / input - 1):P1} {(output < input ? "smaller" : "larger")}";
        report.Child = RustyUi.Tiles(new[]
        {
            RustyUi.Metric("Input", Bytes(input)),
            RustyUi.Metric("Archive", Bytes(output), change),
            RustyUi.Metric("Total time", $"{result.GetProperty("seconds").GetDouble():N1} s", "Includes verification")
        }, 170, 3);
        outputPath.Text = result.GetProperty("path").GetString() ?? "";
        saved.Visibility = Visibility.Visible;
        GoTo(1);
        compressionPages[1].Body.ChangeView(null, 0, null);
        Notify("Archive created. All entries verified.", InfoBarSeverity.Success);
    });

    private async Task RevealOutput()
    {
        var file = await StorageFile.GetFileFromPathAsync(outputPath.Text);
        var options = new FolderLauncherOptions();
        options.ItemsToSelect.Add(file);
        if (!await Launcher.LaunchFolderAsync(await file.GetParentAsync(), options)) Notify("Windows could not show the archive.");
    }

    private async Task OpenPreview()
    {
        if (revision == 0) await Scan();
        else GoTo(1);
        if (revision != 0) { query.Focus(FocusState.Programmatic); query.SelectAll(); }
    }

    private void SourceCommands()
    {
        Root.AllowDrop = true;
        Root.DragOver += (_, args) =>
        {
            args.Handled = true;
            args.AcceptedOperation = !busy && !hostDialog && args.DataView.Contains(StandardDataFormats.StorageItems)
                ? DataPackageOperation.Copy : DataPackageOperation.None;
            args.DragUIOverride.Caption = "Add files and folders to the archive preview";
        };
        Root.Drop += async (_, args) =>
        {
            args.Handled = true;
            if (busy || hostDialog || !args.DataView.Contains(StandardDataFormats.StorageItems)) return;
            var deferral = args.GetDeferral();
            try
            {
                await GuardAsync(async () =>
                {
                    var items = await args.DataView.GetStorageItemsAsync();
                    await AddSources(items.Select(item => item.Path).ToArray());
                });
            }
            finally { deferral.Complete(); }
        };
        void Shortcut(VirtualKey key, Func<Task> action, VirtualKeyModifiers modifiers = VirtualKeyModifiers.Control) =>
            AddAccelerator(key, modifiers, async () => { if (!busy) await GuardAsync(action); });
        Shortcut(VirtualKey.O, AddFiles);
        Shortcut(VirtualKey.O, AddFolders, VirtualKeyModifiers.Control | VirtualKeyModifiers.Shift);
        Shortcut(VirtualKey.F, OpenPreview);
        Shortcut(VirtualKey.R, () => Scan(hostIndex == 1));
        Shortcut(VirtualKey.Enter, () => hostIndex == 0 ? CreateArchive() : BackToCreate());
        AddAccelerator(VirtualKey.Escape, VirtualKeyModifiers.None, async () =>
        {
            if (activeJob != null) await GuardAsync(CancelCompression);
            else if (!busy && hostIndex != 0) GoTo(0);
        });
    }

    private Task BackToCreate()
    {
        GoTo(0);
        return Task.CompletedTask;
    }

    private void BuildPages()
    {
        ReceivePathsAsync = AddSources;
        SourceCommands();
        CanClosePreviewAsync = async () =>
        {
            if (activeJob is { } job)
            {
                if (!await ConfirmAsync("Stop and close?", "Cancellation waits for cleanup. A verified archive already being saved may still complete.", "Stop and close")) return false;
                if (activeJob == job) await CancelCompression();
                await job.Task;
                return true;
            }
            if (busy) Notify("Let this task finish before closing.");
            return !busy;
        };
        AutomationProperties.SetName(sources, "Selected sources");
        AutomationProperties.SetName(query, "Search the preview");
        AutomationProperties.SetName(sort, "Order archive entries");
        AutomationProperties.SetName(paths, "Planned archive paths");
        Task RemoveSelected() => RemoveSources(sources.SelectedItems.Cast<ListViewItem>().Select(item => (string)item.Tag).ToArray());
        sources.KeyDown += async (_, args) =>
        {
            if (args.Key == VirtualKey.Delete) { args.Handled = true; await GuardAsync(RemoveSelected); }
        };
        sourceActions.Child = RustyUi.Toolbar(
            ActionButton("Remove", RemoveSelected), ActionButton("Clear", () => { UpdateInputs([]); return Task.CompletedTask; }),
            ActionButton("Refresh", () => Scan(false)));
        var sourceTools = RustyUi.Toolbar(ActionButton("Add files", AddFiles, true), ActionButton("Add folders", AddFolders), sourceActions);
        var pathHint = Hint("Preserve the folder structure, including empty folders.");
        layout.SelectionChanged += async (_, _) =>
        {
            pathHint.Text = layout.SelectedIndex == 0 ? "Preserve the folder structure, including empty folders."
                : "Flatten the tree. File names must be unique. Empty folders are omitted.";
            InvalidatePreview();
            if (inputs.Count > 0) await GuardAsync(() => Scan(false));
        };
        var sourceHeader = RustyUi.Inset(RustyUi.Cells((RustyUi.Cell("Name", muted: true), 1.2),
            (RustyUi.Cell("Location", muted: true), 1.8)));
        sourceHeader.Padding = new(8, 6, 8, 6);
        sourceList.Child = new StackPanel { Spacing = 4, Children = { sourceHeader, sources } };
        selection.Style = StyleFor("SectionTitle");
        previewAction = ActionButton("Preview archive", OpenPreview);
        ToolTipService.SetToolTip(previewAction, "Preview and search archive paths (Ctrl+F)");
        var sourceCard = Card(new StackPanel
        {
            Spacing = 10,
            Children =
            {
                Beside(selection, previewAction), sourceTools, sourceList, sourceSummary,
                Hint("Hidden files are included. Removing a source never deletes files.")
            }
        });
        var pathsCard = Card(new StackPanel
        {
            Spacing = 6,
            Children =
            {
                layout, pathHint,
                Hint("Local files only. Overlapping paths, links and name conflicts stop the scan.")
            }
        });

        noPreview.Children.Add(RustyUi.Empty("\uE8A1", "No archive paths yet",
            "Add files or folders on Create. You can also drop them here to scan the selection."));
        noPreview.Children.Add(ActionButton("Choose sources", BackToCreate, true));
        paths.SelectionChanged += (_, _) =>
        {
            entryDetails.Visibility = ShowIf(paths.SelectedIndex >= 0);
            if (paths.SelectedIndex < 0) return;
            var entry = pageEntries[paths.SelectedIndex];
            pathDetail.Text = $"{entry.Name}\n{entry.Source}\n{entry.Modified}";
        };
        paths.ItemClick += async (_, args) =>
        {
            int index = paths.Items.IndexOf(args.ClickedItem);
            if (index >= 0) await GuardAsync(() => CopyPath(pageEntries[index].Name));
        };
        var searchTimer = new DispatcherTimer { Interval = TimeSpan.FromMilliseconds(180) };
        Task Search()
        {
            searchTimer.Stop();
            return busy || revision == 0 ? Task.CompletedTask : Browse(0, query.Text);
        }
        searchTimer.Tick += async (_, _) => { searchTimer.Stop(); await GuardAsync(Search); };
        query.TextChanged += (_, _) =>
        {
            searchTimer.Stop();
            if (!busy && revision != 0) searchTimer.Start();
        };
        sort.SelectionChanged += async (_, _) => await GuardAsync(Search);
        filesOnly.Click += async (_, _) => await GuardAsync(Search);
        query.KeyDown += async (_, e) =>
        {
            if (e.Key == Windows.System.VirtualKey.Enter) { e.Handled = true; await GuardAsync(Search); }
        };
        previous.Content = "Previous";
        nextPage.Content = "Next";
        previous.Click += async (_, _) => await GuardAsync(() => Exclusive(() => Browse(Math.Max(first - 100, 0), filter)));
        nextPage.Click += async (_, _) => await GuardAsync(() => Exclusive(() => Browse(first + 100, filter)));
        pathHeader.Style = StyleFor("Inset");
        pathHeader.Child = PathColumns(RustyUi.Cell("Archive path", muted: true), "Modified", "Size", true);
        pathHeader.Padding = new(8, 6, 8, 6);
        noMatches.Child = RustyUi.Empty("\uE721", "No matching paths", "Clear your search or show folder entries to see more paths.");
        entryDetails.Children.Add(RustyUi.Inset(pathDetail));
        entryDetails.Children.Add(RustyUi.Toolbar(
            ActionButton("Copy archive path", () => CopyPath(paths.SelectedIndex < 0 ? null : pageEntries[paths.SelectedIndex].Name)),
            ActionButton("Copy source path", () => CopyPath(paths.SelectedIndex < 0 ? null : pageEntries[paths.SelectedIndex].Source))));
        var filterTools = RustyUi.Toolbar(sort, filesOnly);
        review.Children.Add(Card(new StackPanel
        {
            Spacing = 8,
            Children =
            {
                RustyUi.Pair(summary, RustyUi.Toolbar(ActionButton("Refresh", () => Scan()), ActionButton("Back to create", BackToCreate)), 640, 1.7),
                RustyUi.Pair(Beside(query, ActionButton("Search", Search)), filterTools, 665, 1.25),
                Beside(range, RustyUi.Toolbar(previous, nextPage)),
                pathHeader, paths, noMatches,
                Hint("Select a row to copy its archive path. Search and filters do not change what gets packed."),
                entryDetails
            }
        }));
        var suffix = Caption(".zip");
        suffix.VerticalAlignment = VerticalAlignment.Bottom;
        suffix.Margin = new(0, 0, 0, 8);
        void ShowSuffix()
        {
            var extension = format.SelectedIndex == 1 ? ".tar.gz" : ".zip";
            suffix.Text = archiveName.Text.EndsWith(extension, StringComparison.OrdinalIgnoreCase) ? "" : extension;
        }
        format.SelectionChanged += (_, _) => ShowSuffix();
        archiveName.TextChanged += (_, _) => ShowSuffix();
        var levelHint = Caption("6  ·  Balanced");
        level.ValueChanged += (_, _) => levelHint.Text = $"{level.Value:N0}  ·  {(level.Value < 4 ? "Faster" : level.Value < 7 ? "Balanced" : "Smaller")}";
        level.Header = null;
        AutomationProperties.SetName(level, "Compression level");
        format.HorizontalAlignment = HorizontalAlignment.Stretch;
        var choose = ActionButton("Choose destination", async () =>
        {
            if (await OpenFolderAsync() is string path) directory.Text = path;
        });
        createAction = ActionButton("Create and verify…", CreateArchive, true);
        ToolTipService.SetToolTip(createAction, "Review creation (Ctrl+Enter)");
        var destination = Card(new StackPanel
        {
            Spacing = 10,
            Children =
            {
                Heading("New archive"), format, Beside(archiveName, suffix),
                Beside(Hint("Compression level"), levelHint), level,
                choose, directory,
                Hint("Choose a destination outside the source folders. Archives are not encrypted."),
                createAction
            }
        });
        destination.VerticalAlignment = VerticalAlignment.Top;
        var sourcePane = new StackPanel { Spacing = 12, Children = { sourceCard, pathsCard } };
        AddPage("Create", "\uE8B7", CompressionPage(RustyUi.Pair(sourcePane, destination, 735, 1.56)));
        saved.Children.Add(Card(new StackPanel
        {
            Spacing = 8,
            Children =
            {
                Heading("Archive verified"), report, outputPath, RustyUi.Toolbar(ActionButton("Show in Explorer", RevealOutput, true),
                    ActionButton("Copy output path", () => CopyPath(outputPath.Text)),
                    ActionButton("Done", () => { saved.Visibility = Visibility.Collapsed; return BackToCreate(); }))
            }
        }));
        AddPage("Preview", "\uE8A1", CompressionPage(noPreview, saved, review));
        AddPage("Guide", "\uE82D", ArchiveGuide());
        InvalidatePreview();
    }

    private Grid ArchiveGuide()
    {
        static Border Section(string title, string details) => Card(new StackPanel
        {
            Spacing = 6,
            Children = { Heading(title), new TextBlock { Text = details, TextWrapping = TextWrapping.Wrap } }
        });
        var topics = RustyUi.Tiles(new[]
        {
            Section("Choose a format", "ZIP works with File Explorer. TAR.GZ compresses all entries together, which can help with similar files. Level 1 favors speed, 6 balances speed and size, and 9 favors size. Already compressed files can grow."),
            Section("Check the paths", "Keep folders includes empty folders and hidden files. Files only omits folders. Resolve duplicate names or switch to Keep folders. Select up to 2,048 local files and folders, with at most 100,000 items in 64 levels. Avoid overlapping selections and links."),
            Section("Save and verify", "Choose a new name outside the source folders. The app rescans the selection, builds a temporary archive, then checks every name, size and file digest before saving. Leave the sources alone until it finishes. Cancellation normally removes the temporary file."),
            Section("Local, not encrypted", "No files are uploaded. Anyone with access to the archive can read its contents. Archives preserve file data, not Windows permissions or alternate streams.")
        }, 340, 2);
        static Grid Shortcut(string keys, string action) => RustyUi.Cells((RustyUi.Badge(keys), 1), (Hint(action), 1.8));
        var shortcuts = RustyUi.Tiles(new[]
        {
            Shortcut("Ctrl+O", "Add files"), Shortcut("Ctrl+Shift+O", "Add folders"),
            Shortcut("Ctrl+F", "Search paths"), Shortcut("Ctrl+R", "Refresh"),
            Shortcut("Ctrl+Enter", "Review creation on Create"), Shortcut("Esc", "Cancel or return to Create"),
            Shortcut("Ctrl+B", "Toggle sidebar"), Shortcut("Ctrl+Alt+J", "Worksets and help")
        }, 320, 2);
        return CompressionPage(topics, Card(new StackPanel
        {
            Spacing = 10, Children = { Heading("Keyboard shortcuts"), shortcuts }
        }), ActionButton("Back to create", BackToCreate));
    }
}
