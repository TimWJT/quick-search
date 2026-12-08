using System.Collections.Specialized;
using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Input;
using System.Windows.Interop;
using System.Windows.Media;
using System.Windows.Threading;

namespace QuickFind;

public partial class MainWindow : Window
{
    readonly App app;
    readonly DispatcherTimer refresh;
    CancellationTokenSource? running;
    ResultList? results;
    string lastSearchMs = "";
    bool indexChanged;

    internal MainWindow(App app)
    {
        this.app = app;
        InitializeComponent();

        // Live updates: when files change, re-run the search at most every 0.7 s while the window is open.
        refresh = new DispatcherTimer(TimeSpan.FromMilliseconds(700), DispatcherPriority.Background, (_, _) =>
        {
            refresh!.Stop();
            if (IsVisible && indexChanged) { indexChanged = false; Search(keepPlace: true); }
        }, Dispatcher);
        refresh.Stop();
        app.Index.Changed += () => Dispatcher.BeginInvoke(() =>
        {
            indexChanged = true;
            if (IsVisible && !refresh.IsEnabled) refresh.Start();
        });
        app.StatusChanged += () => Search(keepPlace: true);

        SourceInitialized += (_, _) => UseDarkTitleBar();
        Closing += (_, e) => { e.Cancel = true; Hide(); };
        IsVisibleChanged += (_, _) => { if (IsVisible && indexChanged) refresh.Start(); };
        Search(keepPlace: false);
    }

    public void ShowAndFocus()
    {
        if (!IsVisible) Show();
        if (WindowState == WindowState.Minimized) WindowState = WindowState.Normal;
        Activate();
        Native.SetForegroundWindow(new WindowInteropHelper(this).Handle);
        Box.Focus();
        Box.SelectAll();
    }

    // ---- Searching ----

    void Box_TextChanged(object sender, TextChangedEventArgs e)
    {
        Placeholder.Visibility = Box.Text.Length == 0 ? Visibility.Visible : Visibility.Collapsed;
        Search(keepPlace: false);
    }

    async void Search(bool keepPlace)
    {
        running?.Cancel();
        var cts = running = new CancellationTokenSource();
        var query = Query.Parse(Box.Text);
        if (query.Error is not null) { ShowStatus(query.Error); return; }

        int[] hits;
        var sw = Stopwatch.StartNew();
        try { hits = await Task.Run(() => app.Index.Search(query, cts.Token), cts.Token); }
        catch (OperationCanceledException) { return; }
        if (cts.IsCancellationRequested) return;
        lastSearchMs = $"{sw.ElapsedMilliseconds} ms";

        // Keep the selection and scroll position when only the files changed.
        var keep = keepPlace ? List.SelectedItem as ResultRow : null;
        var scroller = keepPlace ? FindScroller() : null;
        double offset = scroller?.VerticalOffset ?? 0;

        results = new ResultList(app.Index, hits);
        List.ItemsSource = results;

        if (keep is not null && results.IndexOf(keep) is var at && at >= 0) List.SelectedIndex = at;
        else if (results.Count > 0) List.SelectedIndex = 0;
        if (scroller is not null) scroller.ScrollToVerticalOffset(offset);
        else if (results.Count > 0) List.ScrollIntoView(results[0]);

        ShowStatus(null);
    }

    void ShowStatus(string? error)
    {
        var index = app.StatusText();
        if (error is not null) Status.Text = error;
        else if (results is null) Status.Text = index;
        else Status.Text = $"{results.Count:N0} results  ·  {lastSearchMs}  ·  {index}";

        if (app.Loading && (results?.Count ?? 0) == 0) Show(Empty, "Reading your drives…\nThis takes a few seconds.");
        else if (results is { Count: 0 }) Show(Empty, "No matches.\nTry fewer words, or ext:pdf, folder:, *.png, !word.");
        else Empty.Visibility = Visibility.Collapsed;
    }

    static void Show(TextBlock block, string text) { block.Text = text; block.Visibility = Visibility.Visible; }

    ScrollViewer? FindScroller()
    {
        DependencyObject d = List;
        while (d is not ScrollViewer)
        {
            if (VisualTreeHelper.GetChildrenCount(d) == 0) return null;
            d = VisualTreeHelper.GetChild(d, 0);
        }
        return (ScrollViewer)d;
    }

    // ---- Keyboard ----

    protected override void OnPreviewKeyDown(KeyEventArgs e)
    {
        var mods = Keyboard.Modifiers;
        if (e.Key == Key.Escape) { Hide(); e.Handled = true; }
        else if (e.Key == Key.Enter && mods == ModifierKeys.Control) { Reveal(); e.Handled = true; }
        else if (e.Key == Key.Enter && mods == ModifierKeys.None) { Open(); e.Handled = true; }
        else if (e.Key == Key.C && mods == (ModifierKeys.Control | ModifierKeys.Shift)) { CopyPaths(); e.Handled = true; }
        else if ((e.Key is Key.F or Key.L) && mods == ModifierKeys.Control) { Box.Focus(); Box.SelectAll(); e.Handled = true; }
        base.OnPreviewKeyDown(e);
    }

    void Box_PreviewKeyDown(object sender, KeyEventArgs e)
    {
        if (e.Key is Key.Down or Key.PageDown && results is { Count: > 0 })
        {
            int next = Math.Min(results.Count - 1, Math.Max(0, List.SelectedIndex) + (e.Key == Key.Down && List.SelectedIndex >= 0 ? 1 : 0));
            FocusRow(next);
            e.Handled = true;
        }
    }

    void List_PreviewKeyDown(object sender, KeyEventArgs e)
    {
        if (e.Key == Key.Up && List.SelectedIndex <= 0) { Box.Focus(); e.Handled = true; }
        else if (e.Key == Key.C && Keyboard.Modifiers == ModifierKeys.Control) { CopyFiles(); e.Handled = true; }
        else if (e.Key == Key.Back) { Box.Focus(); Box.CaretIndex = Box.Text.Length; }
    }

    /// <summary>Typing while in the list goes to the search box.</summary>
    void List_PreviewTextInput(object sender, TextCompositionEventArgs e)
    {
        Box.Focus();
        Box.Text += e.Text;
        Box.CaretIndex = Box.Text.Length;
        e.Handled = true;
    }

    void FocusRow(int i)
    {
        List.SelectedIndex = i;
        List.ScrollIntoView(results![i]);
        List.UpdateLayout();
        if (List.ItemContainerGenerator.ContainerFromIndex(i) is ListViewItem item) item.Focus();
        else List.Focus();
    }

    // ---- Actions ----

    List<ResultRow> Selected()
    {
        var rows = List.SelectedItems.OfType<ResultRow>().ToList();
        if (rows.Count == 0 && results is { Count: > 0 }) rows.Add(results[0]);
        return rows;
    }

    void Open()
    {
        foreach (var row in Selected().Take(15)) Try(() => Shell.Open(row.FullPath));
    }

    void Reveal()
    {
        foreach (var row in Selected().Take(5)) Try(() => Shell.Reveal(row.FullPath));
    }

    void CopyPaths() => Try(() => Clipboard.SetText(string.Join(Environment.NewLine, Selected().Select(r => r.FullPath))));

    void CopyFiles()
    {
        var files = new StringCollection();
        foreach (var r in Selected()) files.Add(r.FullPath);
        Try(() => Clipboard.SetFileDropList(files));
    }

    void Try(Action action)
    {
        try { action(); }
        catch (Exception e) when (e is not OutOfMemoryException)
        {
            Log.Write("Action failed: " + e.Message);
            Status.Text = "Couldn't do that: " + e.Message;
        }
    }

    void List_MouseDoubleClick(object sender, MouseButtonEventArgs e)
    {
        if (e.OriginalSource is DependencyObject d && ItemsControl.ContainerFromElement(List, d) is ListViewItem) Open();
    }

    void Menu_Opened(object sender, RoutedEventArgs e) =>
        MenuOpen.Header = List.SelectedItems.Count > 1 ? $"_Open {List.SelectedItems.Count} items" : "_Open";

    void Open_Click(object sender, RoutedEventArgs e) => Open();
    void Reveal_Click(object sender, RoutedEventArgs e) => Reveal();
    void CopyPath_Click(object sender, RoutedEventArgs e) => CopyPaths();
    void CopyName_Click(object sender, RoutedEventArgs e) => Try(() => Clipboard.SetText(string.Join(Environment.NewLine, Selected().Select(r => r.Name))));
    void CopyFile_Click(object sender, RoutedEventArgs e) => CopyFiles();

    // ---- Look ----

    [DllImport("dwmapi.dll")]
    static extern int DwmSetWindowAttribute(nint hwnd, int attr, ref int value, int size);

    void UseDarkTitleBar()
    {
        int dark = Theme.Dark ? 1 : 0;
        DwmSetWindowAttribute(new WindowInteropHelper(this).Handle, 20, ref dark, sizeof(int));
    }
}
