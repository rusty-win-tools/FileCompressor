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
    private readonly ListView sources = new() { MaxHeight = 224, SelectionMode = ListViewSelectionMode.Extended };
    private readonly ComboBox layout = new() { Header = "Archive paths", Items = { "Keep folders", "Files only" }, SelectedIndex = 0 };
    private readonly TextBlock selection = new();
    private readonly StackPanel review = new() { Spacing = 12, Visibility = Visibility.Collapsed };
    private readonly StackPanel noPreview = new() { Spacing = 8 };
    private readonly TextBlock summary = new();
    private readonly TextBlock range = new();
    private readonly TextBox query = new() { PlaceholderText = "Search archive paths" };
    private readonly ComboBox sort = new() { Items = { "Path A–Z", "Largest first", "Newest first" }, SelectedIndex = 0 };
    private readonly CheckBox filesOnly = new() { Content = "Hide folder entries" };
    private readonly ListView paths = new() { Height = 242, IsItemClickEnabled = true };
    private readonly List<(string Name, string Source, string Modified)> pageEntries = [];
    private readonly TextBlock pathDetail = SelectableText();
    private readonly TextBlock directory = SelectableText();
    private readonly ComboBox format = new() { Header = "Format", Items = { "ZIP", "TAR.GZ" }, SelectedIndex = 0 };
    private readonly Slider level = new() { Header = "Compression level", Minimum = 1, Maximum = 9, StepFrequency = 1, Value = 6 };
    private readonly TextBox archiveName = new() { Header = "Archive name", Text = "Archive", MaxLength = 255 };
    private readonly StackPanel saved = new() { Spacing = 8, Visibility = Visibility.Collapsed };
    private readonly TextBlock report = SelectableText();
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

    private static StackPanel Tools(params FrameworkElement[] controls)
    {
        var bar = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 8 };
        foreach (var control in controls) bar.Children.Add(control);
        return bar;
    }

    private Grid CompressionPage(params FrameworkElement[] sections)
    {
        var body = new StackPanel { Spacing = 12 };
        foreach (var section in sections) body.Children.Add(section);
        var scroll = new ScrollViewer { Content = body, HorizontalScrollMode = ScrollMode.Disabled };
        var bar = new ProgressBar();
        var status = Caption("");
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
        selection.Text = inputs.Count == 0 ? "Drop files or folders here, or choose Add files (Ctrl+O) or Add folders (Ctrl+Shift+O)." : $"{inputs.Count:N0} sources selected";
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
            var item = new ListViewItem
            {
                Content = path,
                ContextFlyout = new MenuFlyout { Items = { CopyItem("Copy source path", path), remove } }
            };
            ToolTipService.SetToolTip(item, path);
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
        summary.Text = $"{data.GetProperty("files").GetInt32():N0} files  ·  {data.GetProperty("folders").GetInt32():N0} folders  ·  "
            + $"{Bytes(data.GetProperty("bytes").GetUInt64())}  ·  {layout.SelectedItem}";
        selection.Text = $"{inputs.Count:N0} sources  ·  {summary.Text}";
        query.Text = "";
        await Browse(0, "");
        noPreview.Visibility = Visibility.Collapsed;
        review.Visibility = Visibility.Visible;
    }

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
        pathDetail.Text = matches == 0 ? "No matching paths." : "Select a path to see the source file or folder.";
        foreach (var entry in data.GetProperty("rows").EnumerateArray())
        {
            var name = entry.GetProperty("name").GetString() ?? "";
            var source = entry.GetProperty("source").GetString() ?? "";
            var modified = entry.GetProperty("modified").GetString() ?? "Date unavailable";
            pageEntries.Add((name, source, modified));
            var folder = entry.GetProperty("folder").GetBoolean();
            var icon = new FontIcon { Glyph = folder ? "\uE8B7" : "\uE8A5", FontSize = 16 };
            var path = new TextBlock { Text = name, TextTrimming = TextTrimming.CharacterEllipsis };
            var size = Caption(folder ? "Folder" : Bytes(entry.GetProperty("size").GetUInt64()));
            var row = new ListViewItem
            {
                Content = Row(icon, path, size), HorizontalContentAlignment = HorizontalAlignment.Stretch,
                ContextFlyout = new MenuFlyout { Items = { CopyItem("Copy archive path", name), CopyItem("Copy source path", source) } }
            };
            ToolTipService.SetToolTip(row, $"{source}\n{modified}");
            AutomationProperties.SetName(row, $"{name}, {size.Text}");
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
        report.Text = $"{Bytes(input)} → {Bytes(output)}  ·  {change}  ·  {result.GetProperty("seconds").GetDouble():N1} s including verification";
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
        Task RemoveSelected() => RemoveSources(sources.SelectedItems.Cast<ListViewItem>().Select(item => (string)item.Content).ToArray());
        sources.KeyDown += async (_, args) =>
        {
            if (args.Key == VirtualKey.Delete) { args.Handled = true; await GuardAsync(RemoveSelected); }
        };
        var sourceTools = Tools(ActionButton("Add files", AddFiles, true), ActionButton("Add folders", AddFolders),
            ActionButton("Remove", RemoveSelected), ActionButton("Clear", () => { UpdateInputs([]); return Task.CompletedTask; }),
            ActionButton("Refresh", () => Scan(false)));
        var pathHint = Caption("Preserve the folder structure, including empty folders.");
        pathHint.TextWrapping = TextWrapping.Wrap;
        layout.SelectionChanged += async (_, _) =>
        {
            pathHint.Text = layout.SelectedIndex == 0 ? "Preserve the folder structure, including empty folders."
                : "Flatten the tree. File names must be unique. Empty folders are omitted.";
            InvalidatePreview();
            if (inputs.Count > 0) await GuardAsync(() => Scan(false));
        };
        var sourceCard = Card(new StackPanel
        {
            Spacing = 10,
            Children = { Heading("Sources"), selection, sourceTools, sources, Caption("Hidden files are included. Removing sources never deletes files.") }
        });
        var settings = Card(new StackPanel
        {
            Spacing = 10,
            Children =
            {
                Beside(layout, ActionButton("Preview archive", OpenPreview, true)), pathHint,
                Caption("Local files only. Overlapping paths, links and name conflicts stop the scan.")
            }
        });

        noPreview.Children.Add(Heading("No current preview"));
        noPreview.Children.Add(Caption("Select sources and preview them before creating the archive."));
        noPreview.Children.Add(ActionButton("Choose sources", () => { GoTo(0); return Task.CompletedTask; }));
        paths.SelectionChanged += (_, _) =>
        {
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
        var nav = Tools(
            ActionButton("Previous", () => first == 0 ? Task.CompletedTask : Exclusive(() => Browse(Math.Max(first - 100, 0), filter))),
            ActionButton("Next", () => first + 100 >= matches ? Task.CompletedTask : Exclusive(() => Browse(first + 100, filter))),
            ActionButton("Copy archive path", () => CopyPath(paths.SelectedIndex < 0 ? null : pageEntries[paths.SelectedIndex].Name)));
        review.Children.Add(Card(new StackPanel
        {
            Spacing = 8,
            Children =
            {
                Beside(Heading("Archive contents"), Tools(ActionButton("Refresh", () => Scan()), ActionButton("Back to create", BackToCreate))), summary,
                Beside(query, ActionButton("Search", Search)), Tools(sort, filesOnly), paths, Beside(range, nav), pathDetail,
                Caption("Select a row to copy its archive path. Searching never changes which items are included.")
            }
        }));
        var suffix = Caption(".zip");
        suffix.VerticalAlignment = VerticalAlignment.Center;
        void ShowSuffix()
        {
            var extension = format.SelectedIndex == 1 ? ".tar.gz" : ".zip";
            suffix.Text = archiveName.Text.EndsWith(extension, StringComparison.OrdinalIgnoreCase) ? "" : extension;
        }
        format.SelectionChanged += (_, _) => ShowSuffix();
        archiveName.TextChanged += (_, _) => ShowSuffix();
        var levelHint = Caption("6  ·  Balanced");
        level.ValueChanged += (_, _) => levelHint.Text = $"{level.Value:N0}  ·  {(level.Value < 4 ? "Faster" : level.Value < 7 ? "Balanced" : "Smaller")}";
        var destination = Card(new StackPanel
        {
            Spacing = 10,
            Children =
            {
                Heading("New archive"), Beside(level, format), levelHint, Beside(archiveName, suffix),
                Beside(directory, ActionButton("Choose destination", async () =>
                {
                    if (await OpenFolderAsync() is string path) directory.Text = path;
                })),
                Caption("Choose a destination outside the source folders. Archives are not encrypted."),
                ActionButton("Create and verify…", CreateArchive, true)
            }
        });
        AddPage("Create", "\uE8B7", CompressionPage(sourceCard, settings, destination));
        saved.Children.Add(Card(new StackPanel
        {
            Spacing = 8,
            Children =
            {
                Beside(Heading("Archive verified"), ActionButton("Copy output path", () => CopyPath(outputPath.Text))),
                report, outputPath, Tools(ActionButton("Show in Explorer", RevealOutput, true),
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
        return CompressionPage(
            Section("Choose a format", "ZIP works with File Explorer. TAR.GZ compresses all entries together, which can help with similar files. Level 1 favors speed, 6 balances speed and size, and 9 favors size. Already compressed files can grow."),
            Section("Check the paths", "Keep folders includes empty folders and hidden files. Files only omits folders. Resolve duplicate names or switch to Keep folders. Select up to 2,048 local files and folders, with at most 100,000 items in 64 levels. Avoid overlapping selections and links."),
            Section("Save and verify", "Choose a new name outside the source folders. The app rescans the selection, builds a temporary archive, then checks every name, size and file digest before saving. Leave the sources alone until it finishes. Cancellation normally removes the temporary file."),
            Section("Local, not encrypted", "No files are uploaded. Anyone with access to the archive can read its contents. Archives preserve file data, not Windows permissions or alternate streams."),
            Section("Keyboard", "Ctrl+O  Add files     Ctrl+Shift+O  Add folders     Ctrl+F  Search paths\nCtrl+R  Refresh     Ctrl+Enter  Review creation on Create     Esc  Cancel\nCtrl+B  Toggle the sidebar     Ctrl+Alt+J  Worksets and help"),
            ActionButton("Back to create", BackToCreate));
    }
}
