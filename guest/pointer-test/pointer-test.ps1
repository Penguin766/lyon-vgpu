# A stand-in for a game: a window that hides and confines the cursor and
# counts raw mouse motion, as first-person games read it. Esc or 60 s ends it.
#   powershell -ExecutionPolicy Bypass -File pointer-test.ps1 [-Seconds 60] [-Log C:\path.txt]
param([int]$Seconds = 60, [string]$Log = '')
Add-Type -ReferencedAssemblies System.Windows.Forms, System.Drawing -TypeDefinition @'
using System;
using System.Drawing;
using System.Runtime.InteropServices;
using System.Windows.Forms;

public class PointerTest : Form
{
    [StructLayout(LayoutKind.Sequential)]
    struct RAWINPUTDEVICE { public ushort Page, Usage; public uint Flags; public IntPtr Target; }
    [DllImport("user32.dll")] static extern bool RegisterRawInputDevices(RAWINPUTDEVICE[] d, uint n, uint size);
    [DllImport("user32.dll")] static extern uint GetRawInputData(IntPtr h, uint cmd, byte[] data, ref uint size, uint header);
    [DllImport("user32.dll")] static extern bool SetForegroundWindow(IntPtr h);

    public long RawX, RawY, RawEvents;
    readonly Label label = new Label { Dock = DockStyle.Fill, Font = new Font("Segoe UI", 20), ForeColor = Color.White, TextAlign = ContentAlignment.MiddleCenter };
    readonly DateTime end;

    public PointerTest(int seconds)
    {
        end = DateTime.Now.AddSeconds(seconds);
        Text = "lyon pointer test"; BackColor = Color.FromArgb(20, 40, 70);
        FormBorderStyle = FormBorderStyle.None; WindowState = FormWindowState.Maximized; TopMost = true; KeyPreview = true;
        Controls.Add(label);
        KeyDown += (s, e) => { if (e.KeyCode == Keys.Escape) Close(); };
        var t = new Timer { Interval = 50 };
        t.Tick += (s, e) => {
            label.Text = string.Format("A game holds the mouse here (hidden, confined).\nRaw motion: x {0}, y {1} in {2} events\nEsc ends it, or wait {3} s",
                                       RawX, RawY, RawEvents, Math.Max(0, (int)(end - DateTime.Now).TotalSeconds));
            if (DateTime.Now > end) Close();
        };
        t.Start();
        Shown += (s, e) => {
            SetForegroundWindow(Handle); Activate();
            Cursor.Position = new Point(Left + Width / 2, Top + Height / 2);
            Cursor.Clip = Bounds; Cursor.Hide();
            RegisterRawInputDevices(new[] { new RAWINPUTDEVICE { Page = 1, Usage = 2, Flags = 0, Target = Handle } }, 1, (uint)Marshal.SizeOf(typeof(RAWINPUTDEVICE)));
        };
        FormClosed += (s, e) => { Cursor.Clip = Rectangle.Empty; Cursor.Show(); };
    }

    protected override void WndProc(ref Message m)
    {
        if (m.Msg == 0x00FF) // WM_INPUT
        {
            uint size = 0, header = (uint)(8 + 2 * IntPtr.Size);
            GetRawInputData(m.LParam, 0x10000003, null, ref size, header);
            var buf = new byte[size];
            if (GetRawInputData(m.LParam, 0x10000003, buf, ref size, header) == size && BitConverter.ToUInt32(buf, 0) == 0)
            {
                ushort flags = BitConverter.ToUInt16(buf, (int)header);
                if ((flags & 1) == 0) // relative motion, not the tablet's absolute
                {
                    RawX += BitConverter.ToInt32(buf, (int)header + 12);
                    RawY += BitConverter.ToInt32(buf, (int)header + 16);
                    RawEvents++;
                }
            }
        }
        base.WndProc(ref m);
    }
}
'@
$f = New-Object PointerTest $Seconds
[void]$f.ShowDialog()
$r = "raw motion x=$($f.RawX) y=$($f.RawY) events=$($f.RawEvents)"
if ($Log) { $r | Out-File -Encoding ascii $Log } else { Write-Output $r }
