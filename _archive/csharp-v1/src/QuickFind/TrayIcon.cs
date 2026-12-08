using System.Drawing;
using System.Drawing.Drawing2D;
using Forms = System.Windows.Forms;

namespace QuickFind;

/// <summary>Magnifier in the system tray. Click to search; right-click for the menu.</summary>
internal sealed class TrayIcon : IDisposable
{
    readonly App app;
    readonly Forms.NotifyIcon tray;
    readonly Forms.ContextMenuStrip menu = new() { ShowImageMargin = false };
    readonly Icon icon;

    public TrayIcon(App app)
    {
        this.app = app;
        menu.Font = new Font("Segoe UI", 9.5f);
        menu.Opening += (_, _) => BuildMenu();
        BuildMenu();

        using (var bmp = DrawIcon(32)) icon = Icon.FromHandle(bmp.GetHicon());
        tray = new Forms.NotifyIcon { Icon = icon, ContextMenuStrip = menu, Visible = true, Text = "Quick Find" };
        tray.MouseClick += (_, e) => { if (e.Button == Forms.MouseButtons.Left) app.ShowSearch(); };
        app.StatusChanged += UpdateTooltip;
        UpdateTooltip();
    }

    void UpdateTooltip()
    {
        var text = "Quick Find · " + (app.HotkeyWorks ? App.HotkeyText : "") + "\n" + app.StatusText();
        tray.Text = text.Length > 127 ? text[..127] : text;
    }

    void BuildMenu()
    {
        menu.Items.Clear();
        menu.Items.Add(new Forms.ToolStripMenuItem(app.StatusText()) { Enabled = false });
        menu.Items.Add(new Forms.ToolStripSeparator());
        var open = new Forms.ToolStripMenuItem("Search files", null, (_, _) => app.ShowSearch())
        {
            Font = new Font(menu.Font, FontStyle.Bold),
            ShortcutKeyDisplayString = app.HotkeyWorks ? App.HotkeyText : null
        };
        menu.Items.Add(open);
        menu.Items.Add(new Forms.ToolStripMenuItem("Open log folder", null, (_, _) => Shell.Open(Log.Folder)));
        menu.Items.Add(new Forms.ToolStripSeparator());
        menu.Items.Add(new Forms.ToolStripMenuItem("Quit Quick Find", null, (_, _) => app.Quit()));
    }

    /// <summary>A blue magnifying glass. tools/make-icon.ps1 draws the same one for assets/app.ico.</summary>
    internal static Bitmap DrawIcon(int size)
    {
        var bmp = new Bitmap(size, size);
        using var g = Graphics.FromImage(bmp);
        g.SmoothingMode = SmoothingMode.AntiAlias;
        float s = size / 32f;
        var blue = System.Drawing.Color.FromArgb(37, 99, 235);
        using var lens = new Pen(blue, 3.6f * s);
        using var handle = new Pen(blue, 5.2f * s) { StartCap = LineCap.Round, EndCap = LineCap.Round };
        using var fill = new SolidBrush(System.Drawing.Color.FromArgb(70, 147, 197, 253));
        var circle = new RectangleF(3.5f * s, 3.5f * s, 18f * s, 18f * s);
        g.FillEllipse(fill, circle);
        g.DrawEllipse(lens, circle);
        g.DrawLine(handle, 20f * s, 20f * s, 28f * s, 28f * s);
        return bmp;
    }

    public void Dispose()
    {
        tray.Visible = false;
        tray.Dispose();
        menu.Dispose();
        icon.Dispose();
    }
}
