// "BareMetal VI Rebuild.exe": the window of tools/whole.py, which does the work. Select the folder of the game, Start, done.
//
// It needs only what every Windows 10 and 11 has: .NET Framework 4. build_window.py compiles it with the compiler that lies in
// Windows itself (C# 5). All sizes are for 100 % and are multiplied by the scaling of the screen the window is on.
//
// Arguments, for tests only: --home FOLDER (the folder with "tools"), --scale 150, --game FOLDER, --place FOLDER, --start.
using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.Diagnostics;
using System.Drawing;
using System.Drawing.Drawing2D;
using System.IO;
using System.Reflection;
using System.Runtime.CompilerServices;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;
using System.Windows.Forms;

[assembly: AssemblyTitle("BareMetal VI Rebuild")]
[assembly: AssemblyProduct("BareMetal VI Rebuild")]
[assembly: AssemblyVersion("1.0.0.0")]

namespace Rebuild
{
    static class Program
    {
        [STAThread]
        static int Main(string[] args)
        {
            bool first;
            using (new Mutex(true, "Local\\BareMetalVI.Rebuild", out first))
            {
                if (!first)
                {
                    // A second start shows the first window.
                    Native.AllowSetForegroundWindow(-1);
                    Native.PostMessage((IntPtr)0xFFFF, Native.ShowMessage, IntPtr.Zero, IntPtr.Zero);
                    return 0;
                }
                // The code is made ready now: the drive this program lies on may be pulled later, and the window has to say so.
                foreach (Type t in Assembly.GetExecutingAssembly().GetTypes())
                    foreach (MethodBase m in t.GetMembers(BindingFlags.DeclaredOnly | BindingFlags.Instance | BindingFlags.Static | BindingFlags.Public | BindingFlags.NonPublic).OfMethods())
                        if (!m.IsAbstract && !m.ContainsGenericParameters)
                            try { RuntimeHelpers.PrepareMethod(m.MethodHandle); } catch (Exception) { }
                Application.EnableVisualStyles();
                Application.SetCompatibleTextRenderingDefault(false);
                Application.Run(new Main(args));
                return 0;
            }
        }

        static IEnumerable<MethodBase> OfMethods(this MemberInfo[] all)
        {
            foreach (MemberInfo m in all)
                if (m is MethodBase) yield return (MethodBase)m;
        }
    }

    // ---- The look: straight, dark, one accent only for progress and for what is wrong

    static class Look
    {
        public static readonly Color Ground = Color.FromArgb(12, 10, 17), Panel = Color.FromArgb(29, 25, 38), Line = Color.FromArgb(56, 52, 64), Edge = Color.FromArgb(100, 95, 110),
            Text = Color.FromArgb(243, 238, 230), Soft = Color.FromArgb(203, 196, 207), Muted = Color.FromArgb(169, 161, 181), Accent = Color.FromArgb(255, 122, 77);
    }

    class Plate : Button
    {
        public bool Strong;
        bool over, down;

        public Plate()
        {
            SetStyle(ControlStyles.UserPaint | ControlStyles.AllPaintingInWmPaint | ControlStyles.OptimizedDoubleBuffer, true);
            Cursor = Cursors.Hand;
        }

        protected override void OnMouseEnter(EventArgs e) { over = true; Invalidate(); base.OnMouseEnter(e); }
        protected override void OnMouseLeave(EventArgs e) { over = false; Invalidate(); base.OnMouseLeave(e); }
        protected override void OnMouseDown(MouseEventArgs e) { down = true; Invalidate(); base.OnMouseDown(e); }
        protected override void OnMouseUp(MouseEventArgs e) { down = false; Invalidate(); base.OnMouseUp(e); }

        protected override void OnPaint(PaintEventArgs e)
        {
            Color ground = Strong ? (Enabled ? (over ? Color.White : Look.Text) : Look.Line) : (over && Enabled ? Look.Panel : Look.Ground);
            if (down && over) ground = Strong ? Look.Accent : Look.Line;
            Color ink = Strong ? (Enabled ? Look.Ground : Look.Muted) : (Enabled ? Look.Text : Look.Edge);
            using (var b = new SolidBrush(ground)) e.Graphics.FillRectangle(b, ClientRectangle);
            if (!Strong) Frame(e.Graphics, ClientRectangle, Enabled ? Look.Edge : Look.Line, 1);
            if (Focused && ShowFocusCues)
                Frame(e.Graphics, Rectangle.Inflate(ClientRectangle, -3, -3), ink, Math.Max(1, Height / 30));
            TextRenderer.DrawText(e.Graphics, Text, Font, ClientRectangle, ink, TextFormatFlags.HorizontalCenter | TextFormatFlags.VerticalCenter | TextFormatFlags.SingleLine);
        }

        public static void Frame(Graphics g, Rectangle r, Color c, int thick)
        {
            using (var b = new SolidBrush(c))
            {
                g.FillRectangle(b, r.X, r.Y, r.Width, thick);
                g.FillRectangle(b, r.X, r.Bottom - thick, r.Width, thick);
                g.FillRectangle(b, r.X, r.Y, thick, r.Height);
                g.FillRectangle(b, r.Right - thick, r.Y, thick, r.Height);
            }
        }
    }

    // One of three ways, side by side.
    class Choice : RadioButton
    {
        public string Time = "";
        public Font Small;

        public Choice()
        {
            SetStyle(ControlStyles.UserPaint | ControlStyles.AllPaintingInWmPaint | ControlStyles.OptimizedDoubleBuffer | ControlStyles.ResizeRedraw, true);
            Cursor = Cursors.Hand;
        }

        protected override void OnCheckedChanged(EventArgs e) { Invalidate(); base.OnCheckedChanged(e); }

        protected override void OnPaint(PaintEventArgs e)
        {
            using (var b = new SolidBrush(Checked ? Look.Panel : Look.Ground)) e.Graphics.FillRectangle(b, ClientRectangle);
            Plate.Frame(e.Graphics, ClientRectangle, Checked ? Look.Text : Look.Line, Checked ? Math.Max(1, Height / 28) : 1);
            if (Focused && ShowFocusCues) Plate.Frame(e.Graphics, Rectangle.Inflate(ClientRectangle, -Height / 14, -Height / 14), Look.Muted, 1);
            int side = Height / 4;
            var top = new Rectangle(side, Height / 7, Width - side, Height * 3 / 7 - Height / 14);
            var low = new Rectangle(side, Height / 2, Width - side, Height * 5 / 14);
            TextRenderer.DrawText(e.Graphics, Text, Font, top, Look.Text, TextFormatFlags.VerticalCenter | TextFormatFlags.SingleLine | TextFormatFlags.NoPadding);
            TextRenderer.DrawText(e.Graphics, Time, Small ?? Font, low, Look.Muted, TextFormatFlags.VerticalCenter | TextFormatFlags.SingleLine | TextFormatFlags.NoPadding);
        }
    }

    // A text. A folder that is too long is cut in its middle; the whole of it shows when the mouse rests on it.
    class Words : Label
    {
        public bool IsPath;
        static readonly ToolTip tip = new ToolTip();

        public Words() { UseMnemonic = false; SetStyle(ControlStyles.OptimizedDoubleBuffer, true); }

        protected override void OnTextChanged(EventArgs e)
        {
            if (IsPath) tip.SetToolTip(this, Text);
            base.OnTextChanged(e);
        }

        protected override void OnPaint(PaintEventArgs e)
        {
            TextRenderer.DrawText(e.Graphics, Text, Font, ClientRectangle, ForeColor, TextFormatFlags.NoPadding | TextFormatFlags.NoPrefix
                | (IsPath ? TextFormatFlags.SingleLine | TextFormatFlags.PathEllipsis : TextFormatFlags.WordBreak | TextFormatFlags.EndEllipsis)
                | (TextAlign == ContentAlignment.TopRight ? TextFormatFlags.Right : 0));
        }
    }

    class Bar : Control
    {
        double part;

        public Bar() { SetStyle(ControlStyles.UserPaint | ControlStyles.AllPaintingInWmPaint | ControlStyles.OptimizedDoubleBuffer | ControlStyles.ResizeRedraw, true); TabStop = false; AccessibleRole = AccessibleRole.ProgressBar; }

        public double Part { get { return part; } set { part = Math.Max(0, Math.Min(1, value)); AccessibleName = (int)(100 * part) + " %"; Invalidate(); } }

        protected override void OnPaint(PaintEventArgs e)
        {
            using (var b = new SolidBrush(Look.Line)) e.Graphics.FillRectangle(b, ClientRectangle);
            using (var b = new SolidBrush(Look.Accent)) e.Graphics.FillRectangle(b, 0, 0, (int)Math.Round(Width * part), Height);
        }
    }

    // The five steps, one under the other: done, now, still to come.
    class Steps : Control
    {
        public static readonly string[] Names = { "Checking your game", "Translating the game's program for ARM", "Making the game's files", "Putting the app together", "Checking the result" };
        public int Now;
        public double Percent;
        public Font Strong;

        public Steps() { SetStyle(ControlStyles.UserPaint | ControlStyles.AllPaintingInWmPaint | ControlStyles.OptimizedDoubleBuffer | ControlStyles.ResizeRedraw, true); TabStop = false; }

        protected override void OnPaint(PaintEventArgs e)
        {
            e.Graphics.Clear(Look.Ground);
            int row = Height / Names.Length, mark = row * 2 / 5;
            for (int i = 0; i < Names.Length; i++)
            {
                bool now = i + 1 == Now, done = i + 1 < Now;
                int y = i * row;
                using (var b = new SolidBrush(Look.Line)) e.Graphics.FillRectangle(b, 0, y, Width, 1);
                if (now) using (var b = new SolidBrush(Look.Accent)) e.Graphics.FillRectangle(b, 0, y, Math.Max(2, row / 12), row);
                Color ink = now ? Look.Text : done ? Look.Soft : Look.Muted;
                Font font = now ? Strong ?? Font : Font;
                TextFormatFlags flags = TextFormatFlags.VerticalCenter | TextFormatFlags.SingleLine | TextFormatFlags.NoPadding;
                TextRenderer.DrawText(e.Graphics, (i + 1).ToString(), font, new Rectangle(mark, y, row, row), ink, flags);
                TextRenderer.DrawText(e.Graphics, Names[i], font, new Rectangle(mark + row * 3 / 4, y, Width, row), ink, flags);
                string end = done ? "Done" : now ? Percent.ToString("0") + " %" : "";
                TextRenderer.DrawText(e.Graphics, end, font, new Rectangle(0, y, Width - mark / 2, row), ink, flags | TextFormatFlags.Right);
            }
            using (var b = new SolidBrush(Look.Line)) e.Graphics.FillRectangle(b, 0, Names.Length * row - 1, Width, 1);
        }
    }

    // ---- The window

    class Main : Form
    {
        const int W = 860, H = 560, L = 40, R = 820; // the inside at 100 %, and the left and right edge of everything on it
        readonly string home;
        readonly List<Action> places = new List<Action>(); // puts each part where it belongs, for the scaling of now
        readonly Dictionary<string, Font> fonts = new Dictionary<string, Font>();
        readonly Panel start = new Panel(), work = new Panel(), end = new Panel();
        readonly string[] args;
        double scale, fixedScale;

        // first page
        Words gamePath, gameText, placePath, placeText, trouble;
        Plate gameButton, placeButton, go;
        Choice[] speeds;
        // while it works
        Words workTitle, percent, left, now, hint;
        Bar bar;
        Steps steps;
        Plate stop, details;
        // the end
        Words endTitle, endText;
        Words[] next;
        Plate open, close;

        string game = "", place = "", resultFolder = "", appFile = "";
        string gameSeen = "", placeSeen = ""; // what is wrong with each
        bool gameGood, placeGood, broken, working, stopping, closing, ended;
        int asking;
        Engine engine;
        IntPtr taskbar = IntPtr.Zero;
        ITaskbarList3 bars;

        public Main(string[] a)
        {
            args = a;
            home = Argument("--home") ?? AppDomain.CurrentDomain.BaseDirectory;
            home = Path.GetFullPath(home).TrimEnd('\\');
            if (home.EndsWith(":")) home += "\\";
            double s;
            if (double.TryParse(Argument("--scale"), out s)) fixedScale = s / 100;
            Text = "BareMetal VI Rebuild";
            AutoScaleMode = AutoScaleMode.None;
            FormBorderStyle = FormBorderStyle.FixedSingle;
            MaximizeBox = false;
            BackColor = Look.Ground;
            ForeColor = Look.Text;
            StartPosition = FormStartPosition.Manual;
            try { Icon = Icon.ExtractAssociatedIcon(Application.ExecutablePath); } catch (Exception) { }
            foreach (Panel p in new[] { start, work, end })
            {
                p.Visible = p == start;
                Controls.Add(p);
                Panel q = p;
                places.Add(delegate { q.Bounds = Box(0, 0, W, H); });
            }
            MakeStart();
            MakeWork();
            MakeEnd();
        }

        string Argument(string name)
        {
            int i = Array.IndexOf(args, name);
            return i >= 0 && i + 1 < args.Length ? args[i + 1] : null;
        }

        // -- parts and where they stand

        Rectangle Box(int x, int y, int w, int h)
        {
            int l = (int)Math.Round(x * scale), t = (int)Math.Round(y * scale);
            return new Rectangle(l, t, (int)Math.Round((x + w) * scale) - l, (int)Math.Round((y + h) * scale) - t);
        }

        Font Letters(double size, bool strong)
        {
            string key = size + (strong ? "s" : "n") + scale;
            if (!fonts.ContainsKey(key))
                fonts[key] = new Font(strong ? "Segoe UI Semibold" : "Segoe UI", (float)(size * scale), FontStyle.Regular, GraphicsUnit.Pixel);
            return fonts[key];
        }

        T Put<T>(Panel on, T part, int x, int y, int w, int h, double size, bool strong) where T : Control
        {
            on.Controls.Add(part);
            places.Add(delegate { part.Font = Letters(size, strong); part.Bounds = Box(x, y, w, h); });
            return part;
        }

        Words Say(Panel on, string text, int x, int y, int w, int h, double size, bool strong, Color color)
        {
            return Put(on, new Words { Text = text, ForeColor = color, BackColor = Look.Ground }, x, y, w, h, size, strong);
        }

        void Rule(Panel on, int y)
        {
            var line = new Panel { BackColor = Look.Line };
            on.Controls.Add(line);
            places.Add(delegate { line.Bounds = new Rectangle(Box(L, y, 0, 0).X, Box(0, y, 0, 0).Y, Box(L, 0, R - L, 0).Width, 1); });
        }

        void MakeStart()
        {
            Say(start, "Make the game ready for your iPhone", L, 30, R - L, 40, 27, true, Look.Text);
            Say(start, "From your own copy of the game to an app and its files. Your copy is only read, never changed.", L, 74, R - L, 24, 15, false, Look.Muted);

            Rule(start, 118);
            Say(start, "Your game", L, 136, 130, 24, 15, true, Look.Text);
            gamePath = Say(start, "Looking for it ...", 180, 135, 400, 24, 16, false, Look.Text);
            gamePath.IsPath = true;
            gameText = Say(start, "", 180, 160, 400, 42, 14, false, Look.Muted);
            gameButton = Put(start, new Plate { Text = "Select your game folder", Enabled = false, TabIndex = 0 }, 610, 138, 210, 42, 15, true);
            gameButton.Click += delegate { SelectGame(); };

            Rule(start, 208);
            Say(start, "Result", L, 226, 130, 24, 15, true, Look.Text);
            placePath = Say(start, "", 180, 225, 400, 24, 16, false, Look.Text);
            placePath.IsPath = true;
            placeText = Say(start, "", 180, 250, 400, 42, 14, false, Look.Muted);
            placeButton = Put(start, new Plate { Text = "Change", Enabled = false, TabIndex = 1 }, 610, 228, 210, 42, 15, true);
            placeButton.Click += delegate { SelectPlace(); };

            Rule(start, 298);
            Say(start, "The PC works", L, 316, 130, 24, 15, true, Look.Text);
            speeds = new Choice[3];
            string[] names = { "Quietly", "Half", "Nearly all" };
            string[] keys = { "quiet", "half", "full" };
            for (int i = 0; i < 3; i++)
            {
                Choice c = Put(start, new Choice { Text = names[i], Tag = keys[i], Checked = i == 1, TabIndex = 2 + i }, 180 + i * 216, 316, 208, 56, 15, true);
                places.Add(delegate { c.Small = Letters(14, false); });
                speeds[i] = c;
            }
            Rule(start, 390);
            trouble = Say(start, "", L, 400, R - L, 80, 14, false, Look.Accent);
            go = Put(start, new Plate { Text = "Start", Strong = true, Enabled = false, TabIndex = 5 }, L, 494, 180, 46, 17, true);
            go.Click += delegate { Go(); };
            Say(start, "It can be stopped at any time and goes on where it was. The PC stays awake while it works.", 244, 507, R - 244, 24, 14, false, Look.Muted);
        }

        void MakeWork()
        {
            workTitle = Say(work, "", L, 30, R - L, 40, 27, true, Look.Text);
            percent = Say(work, "0 %", L, 84, 200, 58, 44, true, Look.Text);
            left = Say(work, "", 340, 108, R - 340, 26, 17, false, Look.Soft);
            left.TextAlign = ContentAlignment.TopRight;
            bar = new Bar();
            work.Controls.Add(bar);
            places.Add(delegate { bar.Bounds = Box(L, 150, R - L, 10); });
            now = Say(work, "", L, 172, R - L, 24, 14, false, Look.Muted);
            now.IsPath = false;
            steps = Put(work, new Steps(), L, 212, R - L, 200, 15, false);
            places.Add(delegate { steps.Strong = Letters(15, true); });
            hint = Say(work, "", L, 426, R - L, 44, 14, false, Look.Muted);
            stop = Put(work, new Plate { Text = "Stop", TabIndex = 0 }, L, 494, 180, 46, 16, true);
            stop.Click += delegate { Stop(); };
            details = Put(work, new Plate { Text = "Show details", TabIndex = 1 }, 640, 494, 180, 46, 15, true);
            details.Click += delegate { Show(Path.Combine(resultFolder, "rebuild work", "details.txt")); };
        }

        void MakeEnd()
        {
            endTitle = Say(end, "Finished", L, 30, R - L, 40, 27, true, Look.Text);
            endText = Say(end, "", L, 74, R - L, 24, 15, false, Look.Muted);
            endText.IsPath = true;
            Rule(end, 118);
            Say(end, "Onto the iPhone", L, 132, R - L, 26, 17, true, Look.Text);
            next = new Words[4];
            int[] at = { 172, 232, 270, 330 };
            int[] tall = { 46, 24, 46, 24 };
            for (int i = 0; i < 4; i++)
            {
                Say(end, (i + 1).ToString(), L, at[i], 30, 24, 15, true, Look.Accent);
                next[i] = Say(end, "", 76, at[i], R - 76, tall[i], 15, false, Look.Soft);
            }
            Rule(end, 376);
            Say(end, "The same steps are in \"NEXT STEPS.txt\" in the result.", L, 392, R - L, 24, 14, false, Look.Muted);
            open = Put(end, new Plate { Text = "Open the result", Strong = true, TabIndex = 0 }, L, 494, 180, 46, 16, true);
            open.Click += delegate { Show(File.Exists(appFile) ? appFile : resultFolder); };
            close = Put(end, new Plate { Text = "Close", TabIndex = 1 }, 640, 494, 180, 46, 15, true);
            close.Click += delegate { Close(); };
        }

        void Arrange(double wanted, Rectangle? given)
        {
            Rectangle room = Screen.FromHandle(Handle).WorkingArea;
            // On a small screen with a large scaling the window becomes smaller, so that all of it can be seen.
            scale = Math.Min(wanted, Math.Min((room.Width - 16.0) / W, (room.Height - 48.0) / H));
            SuspendLayout();
            foreach (Action put in places) put();
            ResumeLayout();
            Rectangle inside = Box(0, 0, W, H);
            ClientSize = inside.Size;
            // Windows Forms reckons the frame for the first screen; the frame of this one may be another.
            Size = new Size(Width + inside.Width - ClientRectangle.Width, Height + inside.Height - ClientRectangle.Height);
            Location = given.HasValue ? given.Value.Location : new Point(room.X + (room.Width - Width) / 2, room.Y + (room.Height - Height) / 2);
            Invalidate(true);
        }

        // -- what Windows says to the window

        protected override void OnHandleCreated(EventArgs e)
        {
            base.OnHandleCreated(e);
            int yes = 1;
            Native.DwmSetWindowAttribute(Handle, 20, ref yes, 4); // a dark title bar
            Native.DwmSetWindowAttribute(Handle, 33, ref yes, 4); // Windows 11: no round corners
        }

        protected override void OnLoad(EventArgs e)
        {
            base.OnLoad(e);
            Arrange(fixedScale > 0 ? fixedScale : Native.Scaling(Handle), null);
        }

        protected override void OnShown(EventArgs e)
        {
            base.OnShown(e);
            if (!Directory.Exists(Path.Combine(home, "tools")) || !File.Exists(Python))
            {
                broken = true;
                gamePath.Text = placePath.Text = "";
                trouble.Text = "The folder \"tools\" is not beside this program. If you opened it inside a .zip: right-click the .zip, choose \"Extract All\", and start it from there. Otherwise copy the whole folder again.";
                return;
            }
            asking++;
            Ask(delegate { asking--; Buttons(); if (Array.IndexOf(args, "--start") >= 0 && go.Enabled) Go(); }, "look");
        }

        protected override void WndProc(ref Message m)
        {
            if (m.Msg == Native.ShowMessage && Native.ShowMessage != 0)
            {
                if (WindowState == FormWindowState.Minimized) Native.ShowWindow(Handle, 9);
                Native.SetForegroundWindow(Handle);
                return;
            }
            if (m.Msg == 0x02E0 && fixedScale <= 0) // WM_DPICHANGED: another screen, or another scaling
            {
                var r = (Native.Rect)Marshal.PtrToStructure(m.LParam, typeof(Native.Rect));
                Arrange((m.WParam.ToInt64() & 0xFFFF) / 96.0, new Rectangle(r.Left, r.Top, r.Right - r.Left, r.Bottom - r.Top));
                return;
            }
            if (m.Msg == 0x11 && working) // WM_QUERYENDSESSION: Windows shows the reason and lets the person decide
            {
                Native.ShutdownBlockReasonCreate(Handle, "The files for your iPhone are being made. Nothing is lost if you go on: it can be started again.");
                m.Result = IntPtr.Zero;
                return;
            }
            base.WndProc(ref m);
        }

        protected override void OnFormClosing(FormClosingEventArgs e)
        {
            if (working && !closing && e.CloseReason == CloseReason.UserClosing)
            {
                e.Cancel = true;
                if (stopping) { closing = true; return; }
                if (Question.Ask(this, scale, "Stop and close?", "It is still working. What is finished stays, and it goes on when you start it again.", "Stop and close", "Go on working"))
                {
                    if (!working) { Close(); return; }
                    closing = true;
                    Stop();
                }
                return;
            }
            if (engine != null) engine.Kill();
            base.OnFormClosing(e);
        }

        // -- the first page

        string Python { get { return Path.Combine(home, "tools", "python", "python.exe"); } }

        // A short question to whole.py; `then` runs when it is answered.
        void Ask(Action then, params string[] what)
        {
            var e = new Engine(this, Python, home, what);
            bool answered = false;
            e.Said = delegate(string name, Dictionary<string, string> f) { answered = true; Heard(name, f); };
            e.Ended = delegate(int code, string last)
            {
                if (!answered)
                {
                    broken = true;
                    trouble.Text = Directory.Exists(Path.Combine(home, "tools"))
                        ? "The program does not start. It needs Windows 10 or 11 with 64 bit. If it has that, copy the whole folder again. (" + code + (last == "" ? "" : ": " + last) + ")"
                        : "The drive with this program is not connected any more. Connect it again, then start the program again.";
                }
                then();
            };
            e.Start();
        }

        void SelectGame()
        {
            string path = Folder.Choose(Handle, "Select the folder of your game", Directory.Exists(game) ? game : "");
            if (path == null) return;
            CheckGame(path);
        }

        void CheckGame(string path)
        {
            gamePath.Text = path;
            gameText.Text = "Checking it ...";
            gameGood = false;
            asking++;
            Buttons();
            Ask(delegate { asking--; Buttons(); }, "game", path);
        }

        void SelectPlace()
        {
            string path = Folder.Choose(Handle, "Select where the result goes", Directory.Exists(place) ? place : Path.GetDirectoryName(place) ?? "");
            if (path == null) return;
            CheckPlace(path);
        }

        void CheckPlace(string path)
        {
            placePath.Text = path;
            placeText.Text = "Checking it ...";
            placeGood = false;
            asking++;
            Buttons();
            Ask(delegate { asking--; Buttons(); }, "place", path, "--game", game);
        }

        // The buttons, and the one text that says why it cannot start.
        void Buttons()
        {
            gameButton.Enabled = placeButton.Enabled = asking == 0 && !broken;
            gameButton.Strong = !gameGood;
            go.Enabled = gameGood && placeGood && asking == 0 && !broken;
            gameButton.Invalidate();
            if (go.Enabled && !(ActiveControl is Choice)) go.Focus();
        }

        void Heard(string name, Dictionary<string, string> f)
        {
            string text = Get(f, "text"), path = Get(f, "path");
            switch (name)
            {
                case "broken":
                    broken = true;
                    gamePath.Text = "";
                    trouble.Text = text;
                    break;
                case "game":
                    gameGood = true;
                    game = path;
                    gamePath.Text = path;
                    gameText.ForeColor = Look.Muted;
                    gameText.Text = text;
                    gameSeen = "";
                    Sum();
                    break;
                case "nogame":
                    gameGood = false;
                    bool first = game == "" && gamePath.Text.StartsWith("Looking");
                    if (first) gamePath.Text = "Not found on this PC";
                    gameText.ForeColor = first ? Look.Muted : Look.Accent;
                    gameText.Text = first ? "Choose the folder with it." : "This folder cannot be used.";
                    gameSeen = first && text.StartsWith("I did not") ? "" : text;
                    Sum();
                    break;
                case "place":
                    placeGood = true;
                    place = path;
                    placePath.Text = path;
                    placeText.ForeColor = Look.Muted;
                    placeText.Text = text + ".";
                    placeSeen = "";
                    Sum();
                    break;
                case "noplace":
                    placeGood = false;
                    placePath.Text = path;
                    place = path;
                    placeText.ForeColor = Look.Accent;
                    placeText.Text = "This place cannot be used.";
                    placeSeen = text;
                    Sum();
                    break;
                case "ways":
                    foreach (Choice c in speeds)
                    {
                        c.Time = Get(f, (string)c.Tag);
                        c.AccessibleName = c.Text + ", " + c.Time;
                        c.Checked = (string)c.Tag == Get(f, "chosen");
                        c.Invalidate();
                    }
                    break;
            }
        }

        void Sum()
        {
            trouble.ForeColor = Look.Accent;
            trouble.Text = gameSeen != "" ? gameSeen : placeSeen;
        }

        static string Get(Dictionary<string, string> f, string key)
        {
            string v;
            return f.TryGetValue(key, out v) ? v : "";
        }

        // -- the work

        void Go()
        {
            if (working || !go.Enabled) return;
            string speed = "half";
            foreach (Choice c in speeds) if (c.Checked) speed = (string)c.Tag;
            resultFolder = place;
            working = true;
            stopping = closing = ended = false;
            trouble.Text = hint.Text = left.Text = "";
            workTitle.Text = "Working";
            percent.Text = "0 %";
            bar.Part = 0;
            now.Text = "Starting ...";
            steps.Now = 1;
            steps.Percent = 0;
            stop.Enabled = true;
            stop.Text = "Stop";
            if (SystemInformation.PowerStatus.PowerLineStatus == PowerLineStatus.Offline)
                hint.Text = "The PC runs on its battery. Connect the charger.";
            Page(work);
            stop.Focus();
            engine = new Engine(this, Python, home, new[] { "run", "--game", game, "--to", place, "--speed", speed });
            engine.Said = Working;
            engine.Ended = Ended;
            engine.Start();
        }

        void Page(Panel which)
        {
            foreach (Panel p in new[] { start, work, end }) p.Visible = p == which;
        }

        void Working(string name, Dictionary<string, string> f)
        {
            switch (name)
            {
                case "step":
                    double all = Number(Get(f, "all")), part = Number(Get(f, "percent"));
                    steps.Now = (int)Number(Get(f, "number"));
                    steps.Percent = part;
                    steps.Invalidate();
                    workTitle.Text = "Step " + steps.Now + " of " + Steps.Names.Length + ": " + Get(f, "name");
                    percent.Text = Math.Floor(all).ToString("0") + " %";
                    bar.Part = all / 100;
                    Text = percent.Text + " - BareMetal VI Rebuild";
                    if (!stopping)
                    {
                        left.Text = TimeLeft(Number(Get(f, "left")));
                        now.Text = Get(f, "text");
                    }
                    Taskbar(2, all);
                    break;
                case "places":
                    resultFolder = Get(f, "to");
                    break;
                case "hint":
                    hint.Text = Get(f, "text");
                    break;
                case "stopping":
                    now.Text = Get(f, "text");
                    break;
                case "done":
                    ended = true;
                    resultFolder = Get(f, "to");
                    appFile = Get(f, "app");
                    endText.Text = resultFolder;
                    string[] lines = Get(f, "next").Split('\n');
                    for (int i = 0; i < next.Length; i++) next[i].Text = i < lines.Length ? lines[i] : "";
                    Finish(end);
                    open.Focus();
                    Notice();
                    break;
                case "stopped":
                case "problem":
                    ended = true;
                    Finish(start);
                    trouble.ForeColor = name == "problem" ? Look.Accent : Look.Soft;
                    trouble.Text = Get(f, "text");
                    if (name == "problem") Notice();
                    break;
            }
        }

        static double Number(string s)
        {
            double v;
            return double.TryParse(s, System.Globalization.NumberStyles.Float, System.Globalization.CultureInfo.InvariantCulture, out v) ? v : 0;
        }

        // As left_words() in whole.py.
        static string TimeLeft(double s)
        {
            if (s < 90) return "about a minute left";
            if (s < 5400) return "about " + Math.Round(s / 60) + " minutes left";
            double h = s / 3600;
            if (h < 1.75) return "about 1 and a half hours left";
            return h < 60 ? "about " + Math.Round(h) + " hours left" : "about " + Math.Round(h / 24) + " days left";
        }

        void Finish(Panel to)
        {
            working = false;
            Text = "BareMetal VI Rebuild";
            Native.ShutdownBlockReasonDestroy(Handle);
            Taskbar(0, 0);
            Page(to);
            ActiveControl = null;
            Buttons();
        }

        void Ended(int code, string last)
        {
            engine = null;
            if (!ended)
            {
                // It ended without a word: its drive was pulled, or somebody ended it.
                Finish(start);
                trouble.ForeColor = Look.Accent;
                trouble.Text = !Directory.Exists(Path.Combine(home, "tools")) ? "The drive with this program is not connected any more. Connect it again, then press Start: it goes on."
                    : !Directory.Exists(resultFolder) ? "The drive with the result is not connected any more. Connect it again, then press Start: it goes on."
                    : "The work ended without a reason that can be shown. Press Start: it goes on where it was. (" + code + ")";
                if (!closing) Notice();
            }
            if (closing) { Close(); return; }
            // What was made, or what else changed on the drive, changes what is needed.
            if (!end.Visible && !broken && Directory.Exists(Path.Combine(home, "tools")))
            {
                asking++;
                Buttons();
                string text = trouble.Text;
                Color color = trouble.ForeColor;
                Ask(delegate
                {
                    asking--;
                    bool pulled = text.Contains("not connected");
                    if (pulled && !placeGood) { placeGood = true; placeText.ForeColor = Look.Muted; placeText.Text = "Not connected at the moment."; } // Start looks again
                    if (placeSeen == "" || pulled) { trouble.ForeColor = color; trouble.Text = text; }
                    Buttons();
                }, "place", place, "--game", game);
            }
        }

        void Stop()
        {
            if (!working || stopping) return;
            stopping = true;
            stop.Enabled = false;
            stop.Text = "Stopping ...";
            now.Text = "Stopping. This can take some seconds.";
            left.Text = "";
            if (engine != null) engine.Stop();
        }

        void Show(string path)
        {
            try
            {
                if (path.EndsWith(".txt")) Process.Start("notepad.exe", Engine.Quote(path));
                else if (File.Exists(path)) Process.Start("explorer.exe", "/select," + Engine.Quote(path));
                else Process.Start("explorer.exe", Engine.Quote(path));
            }
            catch (Exception) { }
        }

        // Finished, or in trouble, and the person looks at something else: the taskbar says so.
        void Notice()
        {
            if (Form.ActiveForm != this) Native.FlashWindow(Handle, true);
        }

        void Taskbar(int state, double percent)
        {
            try
            {
                if (bars == null) { bars = (ITaskbarList3)new TaskbarList(); bars.HrInit(); }
                bars.SetProgressState(Handle, state);
                if (state != 0) bars.SetProgressValue(Handle, (ulong)(percent * 10), 1000);
            }
            catch (Exception) { }
        }
    }

    // A question with two answers, in the look of the window.
    static class Question
    {
        public static bool Ask(Form over, double scale, string title, string text, string yes, string no)
        {
            using (var q = new Form())
            using (var strong = new Font("Segoe UI Semibold", (float)(20 * scale), FontStyle.Regular, GraphicsUnit.Pixel))
            using (var normal = new Font("Segoe UI", (float)(15 * scale), FontStyle.Regular, GraphicsUnit.Pixel))
            using (var button = new Font("Segoe UI Semibold", (float)(15 * scale), FontStyle.Regular, GraphicsUnit.Pixel))
            {
                Func<int, int, int, int, Rectangle> box = delegate(int x, int y, int w, int h) { return new Rectangle((int)(x * scale), (int)(y * scale), (int)(w * scale), (int)(h * scale)); };
                q.Text = over.Text;
                q.AutoScaleMode = AutoScaleMode.None;
                q.FormBorderStyle = FormBorderStyle.FixedDialog;
                q.MaximizeBox = q.MinimizeBox = q.ShowInTaskbar = false;
                q.ShowIcon = false;
                q.BackColor = Look.Ground;
                q.StartPosition = FormStartPosition.CenterParent;
                q.ClientSize = box(0, 0, 480, 190).Size;
                q.Controls.Add(new Words { Text = title, Font = strong, ForeColor = Look.Text, Bounds = box(28, 22, 424, 30) });
                q.Controls.Add(new Words { Text = text, Font = normal, ForeColor = Look.Soft, Bounds = box(28, 60, 424, 48) });
                var stay = new Plate { Text = no, Font = button, Bounds = box(28, 122, 200, 42), DialogResult = DialogResult.Cancel, Strong = true, TabIndex = 0 };
                var leave = new Plate { Text = yes, Font = button, Bounds = box(252, 122, 200, 42), DialogResult = DialogResult.Yes, TabIndex = 1 };
                q.Controls.Add(stay);
                q.Controls.Add(leave);
                q.CancelButton = stay;
                q.HandleCreated += delegate { int on = 1; Native.DwmSetWindowAttribute(q.Handle, 20, ref on, 4); Native.DwmSetWindowAttribute(q.Handle, 33, ref on, 4); };
                return q.ShowDialog(over) == DialogResult.Yes;
            }
        }
    }

    // ---- whole.py: a program without a window, and the lines it says

    class Engine
    {
        public Action<string, Dictionary<string, string>> Said;
        public Action<int, string> Ended; // its exit code, and the last line that was no event
        readonly Control window;
        readonly Process process = new Process();
        string last = "";
        bool started;

        public Engine(Control window, string python, string home, string[] what)
        {
            this.window = window;
            var line = new StringBuilder("-B " + Quote(Path.Combine(home, "tools", "whole.py")));
            foreach (string w in what) line.Append(' ').Append(Quote(w));
            line.Append(" --window");
            var i = new ProcessStartInfo(python, line.ToString())
            {
                UseShellExecute = false, CreateNoWindow = true, RedirectStandardInput = true, RedirectStandardOutput = true, RedirectStandardError = true,
                StandardOutputEncoding = new UTF8Encoding(false), StandardErrorEncoding = new UTF8Encoding(false), WorkingDirectory = Environment.SystemDirectory
            };
            foreach (string name in new[] { "PYTHONHOME", "PYTHONPATH", "PYTHONSTARTUP" }) i.EnvironmentVariables.Remove(name);
            i.EnvironmentVariables["PYTHONNOUSERSITE"] = "1";
            i.EnvironmentVariables["PYTHONIOENCODING"] = "utf-8";
            process.StartInfo = i;
        }

        public void Start()
        {
            new Thread(Run) { IsBackground = true }.Start();
        }

        void Run()
        {
            int code = -1;
            try
            {
                process.Start();
                started = true;
                var errors = new Thread(delegate() { try { string l; while ((l = process.StandardError.ReadLine()) != null) if (l.Trim() != "") last = l.Trim(); } catch (Exception) { } }) { IsBackground = true };
                errors.Start();
                string line;
                while ((line = process.StandardOutput.ReadLine()) != null) Event(line);
                process.WaitForExit();
                errors.Join(1000);
                code = process.ExitCode;
            }
            catch (Exception e) { last = e.Message; }
            Tell(delegate { Ended(code, last); });
        }

        void Event(string line)
        {
            string[] parts = line.Split('\t');
            if (parts.Length < 2) { if (line.Trim() != "") last = line.Trim(); return; }
            var fields = new Dictionary<string, string>();
            for (int i = 1; i < parts.Length; i++)
            {
                int at = parts[i].IndexOf('=');
                if (at > 0) fields[parts[i].Substring(0, at)] = Plain(parts[i].Substring(at + 1));
            }
            Tell(delegate { Said(parts[0], fields); });
        }

        static string Plain(string s)
        {
            var b = new StringBuilder();
            for (int i = 0; i < s.Length; i++)
                if (s[i] == '\\' && i + 1 < s.Length) { i++; b.Append(s[i] == 'n' ? '\n' : s[i] == 't' ? '\t' : s[i]); }
                else b.Append(s[i]);
            return b.ToString();
        }

        void Tell(Action what)
        {
            try { window.BeginInvoke(what); } catch (InvalidOperationException) { }
        }

        public void Stop()
        {
            try { process.StandardInput.Write("stop\n"); process.StandardInput.Close(); } catch (Exception) { }
        }

        // Its helpers end with it: whole.py holds them on a leash.
        public void Kill()
        {
            try { if (started && !process.HasExited) process.Kill(); } catch (Exception) { }
        }

        // As Windows takes an argument apart again: strokes count only before a quotation mark.
        public static string Quote(string s)
        {
            var b = new StringBuilder("\"");
            int strokes = 0;
            foreach (char c in s)
            {
                if (c == '\\') { strokes++; continue; }
                b.Append('\\', c == '"' ? 2 * strokes + 1 : strokes);
                strokes = 0;
                b.Append(c);
            }
            return b.Append('\\', 2 * strokes).Append('"').ToString();
        }
    }

    // ---- Windows

    static class Folder
    {
        // The folder dialog of Windows, the one with the side bar. null: nothing was chosen.
        public static string Choose(IntPtr over, string title, string begin)
        {
            IFileOpenDialog d = null;
            try
            {
                d = (IFileOpenDialog)new FileOpenDialog();
                uint options;
                d.GetOptions(out options);
                d.SetOptions(options | 0x20 | 0x40 | 0x800); // folders, only real ones, and they have to be there
                d.SetTitle(title);
                d.SetOkButtonLabel("Select this folder");
                IShellItem item;
                Guid id = typeof(IShellItem).GUID;
                if (begin != "" && Native.SHCreateItemFromParsingName(begin, IntPtr.Zero, ref id, out item) == 0) d.SetFolder(item);
                if (d.Show(over) != 0) return null;
                d.GetResult(out item);
                string path;
                item.GetDisplayName(0x80058000, out path);
                return path;
            }
            catch (COMException)
            {
                using (var old = new FolderBrowserDialog { Description = title, SelectedPath = begin }) return old.ShowDialog() == DialogResult.OK ? old.SelectedPath : null;
            }
            finally { if (d != null) Marshal.ReleaseComObject(d); }
        }
    }

    [ComImport, Guid("DC1C5A9C-E88A-4dde-A5A1-60F82A20AEF7")]
    class FileOpenDialog { }

    [ComImport, Guid("43826D1E-E718-42EE-BC55-A1E261C37BFE"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IShellItem
    {
        void BindToHandler(IntPtr a, ref Guid b, ref Guid c, out IntPtr d);
        void GetParent(out IShellItem a);
        void GetDisplayName(uint kind, [MarshalAs(UnmanagedType.LPWStr)] out string name);
    }

    [ComImport, Guid("42F85136-DB7E-439C-85F1-E4075D135FC8"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IFileOpenDialog // IModalWindow and IFileDialog, up to what is used here
    {
        [PreserveSig] int Show(IntPtr over);
        void SetFileTypes(uint a, IntPtr b);
        void SetFileTypeIndex(uint a);
        void GetFileTypeIndex(out uint a);
        void Advise(IntPtr a, out uint b);
        void Unadvise(uint a);
        void SetOptions(uint a);
        void GetOptions(out uint a);
        void SetDefaultFolder(IShellItem a);
        void SetFolder(IShellItem a);
        void GetFolder(out IShellItem a);
        void GetCurrentSelection(out IShellItem a);
        void SetFileName([MarshalAs(UnmanagedType.LPWStr)] string a);
        void GetFileName([MarshalAs(UnmanagedType.LPWStr)] out string a);
        void SetTitle([MarshalAs(UnmanagedType.LPWStr)] string a);
        void SetOkButtonLabel([MarshalAs(UnmanagedType.LPWStr)] string a);
        void SetFileNameLabel([MarshalAs(UnmanagedType.LPWStr)] string a);
        void GetResult(out IShellItem a);
    }

    [ComImport, Guid("56FDF344-FD6D-11d0-958A-006097C9A090")]
    class TaskbarList { }

    [ComImport, Guid("EA1AFB91-9E28-4B86-90E9-9E9F8A5EEFAF"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface ITaskbarList3
    {
        void HrInit();
        void AddTab(IntPtr a);
        void DeleteTab(IntPtr a);
        void ActivateTab(IntPtr a);
        void SetActiveAlt(IntPtr a);
        void MarkFullscreenWindow(IntPtr a, [MarshalAs(UnmanagedType.Bool)] bool b);
        void SetProgressValue(IntPtr window, ulong done, ulong total);
        void SetProgressState(IntPtr window, int state);
    }

    static class Native
    {
        [StructLayout(LayoutKind.Sequential)]
        public struct Rect { public int Left, Top, Right, Bottom; }

        public static readonly int ShowMessage = RegisterWindowMessage("BareMetalVI.Rebuild.Show");

        [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int RegisterWindowMessage(string name);
        [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr to, int message, IntPtr a, IntPtr b);
        [DllImport("user32.dll")] public static extern bool AllowSetForegroundWindow(int process);
        [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr window);
        [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr window, int how);
        [DllImport("user32.dll")] public static extern bool FlashWindow(IntPtr window, bool on);
        [DllImport("user32.dll")] static extern int GetDpiForWindow(IntPtr window);
        [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern bool ShutdownBlockReasonCreate(IntPtr window, string why);
        [DllImport("user32.dll")] public static extern bool ShutdownBlockReasonDestroy(IntPtr window);
        [DllImport("dwmapi.dll")] public static extern int DwmSetWindowAttribute(IntPtr window, int what, ref int value, int size);
        [DllImport("shell32.dll", CharSet = CharSet.Unicode)]
        public static extern int SHCreateItemFromParsingName(string path, IntPtr a, ref Guid kind, out IShellItem item);

        public static double Scaling(IntPtr window)
        {
            try { return GetDpiForWindow(window) / 96.0; }
            catch (EntryPointNotFoundException) { using (Graphics g = Graphics.FromHwnd(window)) return g.DpiX / 96.0; }
        }
    }
}
