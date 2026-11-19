using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;

namespace DashboardMeasure
{
    public struct ScreenRect
    {
        public int X;
        public int Y;
        public int Width;
        public int Height;

        public ScreenRect(int x, int y, int width, int height)
        {
            X = x;
            Y = y;
            Width = width;
            Height = height;
        }
    }

    public sealed class ScreenImage
    {
        public int Left;
        public int Top;
        public int Width;
        public int Height;
        public int[] Pixels;
    }

    public sealed class ScenarioStopException : Exception
    {
        public ScenarioStopException(string reason) : base(reason)
        {
        }
    }

    public sealed class InputRun
    {
        public int Sent;
        public double ElapsedMs;
        public string StopReason;
        public double[] CallMs;
    }

    public sealed class ScreenChangeRun
    {
        public int Sent;
        public double ElapsedMs;
        public string StopReason;
        public double[] PressMs;
        public double[] ReleaseMs;
        public double[] ChangeMs;
        public double[] BeforeChangeMs;
        public double[] CaptureMs;
        public double[] SampleIntervalMs;
    }

    public sealed class ChangeSearch
    {
        public string StopReason;
        public ScreenRect Changed;
    }

    public sealed class ScreenGrabber : IDisposable
    {
        readonly int width;
        readonly int height;
        readonly IntPtr screen;
        readonly IntPtr memory;
        readonly IntPtr bitmap;
        readonly IntPtr previous;

        public ScreenGrabber(int width, int height)
        {
            this.width = width;
            this.height = height;
            screen = Desktop.GetScreenContext();
            memory = Desktop.CreateMemoryContext(screen);
            bitmap = Desktop.CreateScreenBitmap(screen, width, height);
            previous = Desktop.SelectIntoContext(memory, bitmap);
        }

        public int[] Capture(int left, int top)
        {
            return Desktop.CopyScreenPixels(screen, memory, bitmap, previous, left, top, width, height);
        }

        public void Dispose()
        {
            Desktop.ReleaseGrabber(screen, memory, bitmap, previous);
        }
    }

    public sealed class FillShareSampler
    {
        const double STOP_CHECK_MS = 20.0;
        readonly List<double> shares = new List<double>();
        readonly List<double> takenAtMs = new List<double>();
        readonly List<double> captureMs = new List<double>();
        readonly Thread thread;
        volatile bool stopping;

        public FillShareSampler(int left, int top, int width, double periodMs, int[] fillColors, int trackColor, int tolerance)
        {
            PeriodMs = periodMs;
            thread = new Thread(() =>
            {
                var clock = Stopwatch.StartNew();
                for (int index = 0; !stopping; index++)
                {
                    double dueMs = index * periodMs;
                    while (!stopping && dueMs - clock.Elapsed.TotalMilliseconds > STOP_CHECK_MS)
                    {
                        Desktop.WaitUntil(clock, clock.Elapsed.TotalMilliseconds + STOP_CHECK_MS);
                    }
                    if (stopping)
                    {
                        break;
                    }
                    Desktop.WaitUntil(clock, dueMs);
                    double startedMs = clock.Elapsed.TotalMilliseconds;
                    ScreenImage row = Desktop.CaptureScreen(left, top, width, 1);
                    double endedMs = clock.Elapsed.TotalMilliseconds;
                    shares.Add(Desktop.ReadFillShare(row, fillColors, trackColor, tolerance));
                    takenAtMs.Add((startedMs + endedMs) / 2.0);
                    captureMs.Add(endedMs - startedMs);
                }
            });
            thread.IsBackground = true;
            thread.Start();
        }

        public double PeriodMs { get; private set; }

        public double[] Shares
        {
            get { return shares.ToArray(); }
        }

        public double[] TakenAtMs
        {
            get { return takenAtMs.ToArray(); }
        }

        public double[] CaptureMs
        {
            get { return captureMs.ToArray(); }
        }

        public void Stop()
        {
            stopping = true;
            thread.Join();
        }
    }

    public static class Desktop
    {
        const int SW_RESTORE = 9;
        const int VREFRESH = 116;
        const uint GA_ROOT = 2;
        const uint GW_OWNER = 4;
        const uint INPUT_MOUSE = 0;
        const uint MOUSEEVENTF_LEFTDOWN = 0x0002;
        const uint MOUSEEVENTF_LEFTUP = 0x0004;
        const uint MOUSEEVENTF_WHEEL = 0x0800;
        const uint SRCCOPY = 0x00CC0020;
        const uint WM_CLOSE = 0x0010;
        const uint CREATE_WAITABLE_TIMER_HIGH_RESOLUTION = 0x00000002;
        const uint TIMER_ALL_ACCESS = 0x001F0003;
        const uint INFINITE = 0xFFFFFFFF;
        const uint MOUSEEVENTF_MOVE = 0x0001;
        const uint MOUSEEVENTF_ABSOLUTE = 0x8000;
        const uint MOUSEEVENTF_VIRTUALDESK = 0x4000;
        const uint WM_NCHITTEST = 0x0084;
        const uint SMTO_ABORTIFHUNG = 0x0002;
        const uint HIT_TEST_TIMEOUT_MS = 1000;
        const long HTBOTTOMRIGHT = 17;
        const int SM_XVIRTUALSCREEN = 76;
        const int SM_YVIRTUALSCREEN = 77;
        const int SM_CXVIRTUALSCREEN = 78;
        const int SM_CYVIRTUALSCREEN = 79;
        const int ABSOLUTE_RANGE = 65536;
        const int ABSOLUTE_MOVE_SLACK_PX = 1;
        const int CORNER_SEARCH_PX = 24;
        const int MIN_TRACK_WIDTH = 100;
        const int FOREGROUND_WAIT_MS = 1500;
        const double SPIN_BELOW_MS = 0.5;
        static readonly IntPtr PER_MONITOR_AWARE_V2 = new IntPtr(-4);

        public static void EnablePerMonitorDpi()
        {
            SetProcessDpiAwarenessContext(PER_MONITOR_AWARE_V2);
        }

        public static IntPtr FindTopWindow(int[] processIds, string className)
        {
            var owners = new HashSet<uint>();
            foreach (int id in processIds)
            {
                owners.Add((uint)id);
            }
            IntPtr found = IntPtr.Zero;
            long foundArea = 0;
            EnumWindows((window, _) =>
            {
                uint owner;
                GetWindowThreadProcessId(window, out owner);
                if (!owners.Contains(owner) || !IsWindowVisible(window))
                {
                    return true;
                }
                if (GetWindow(window, GW_OWNER) != IntPtr.Zero || GetWindowTextLength(window) == 0)
                {
                    return true;
                }
                if (!string.IsNullOrEmpty(className) && ReadClassName(window) != className)
                {
                    return true;
                }
                NativeRect rect;
                GetWindowRect(window, out rect);
                long area = (long)(rect.Right - rect.Left) * (rect.Bottom - rect.Top);
                if (area > foundArea)
                {
                    found = window;
                    foundArea = area;
                }
                return true;
            }, IntPtr.Zero);
            return found;
        }

        public static IntPtr FindChildWindow(IntPtr parent, string className)
        {
            return FindWindowEx(parent, IntPtr.Zero, className, null);
        }

        public static string ReadClassName(IntPtr window)
        {
            var name = new StringBuilder(256);
            GetClassName(window, name, name.Capacity);
            return name.ToString();
        }

        public static string ReadTitle(IntPtr window)
        {
            var title = new StringBuilder(512);
            GetWindowText(window, title, title.Capacity);
            return title.ToString();
        }

        public static ScreenRect ReadWindowRect(IntPtr window)
        {
            NativeRect rect;
            GetWindowRect(window, out rect);
            return new ScreenRect(rect.Left, rect.Top, rect.Right - rect.Left, rect.Bottom - rect.Top);
        }

        public static ScreenRect ReadClientRect(IntPtr window)
        {
            NativeRect rect;
            GetClientRect(window, out rect);
            var origin = new NativePoint();
            ClientToScreen(window, ref origin);
            return new ScreenRect(origin.X, origin.Y, rect.Right, rect.Bottom);
        }

        public static int ReadRefreshRate()
        {
            IntPtr screen = GetDC(IntPtr.Zero);
            int rate = GetDeviceCaps(screen, VREFRESH);
            ReleaseDC(IntPtr.Zero, screen);
            return rate;
        }

        public static int ReadSystemDpi()
        {
            return (int)GetDpiForSystem();
        }

        public static bool MoveWindowTo(IntPtr window, int x, int y, int width, int height)
        {
            return MoveWindow(window, x, y, width, height, true);
        }

        public static bool BringToForeground(IntPtr window)
        {
            if (IsIconic(window))
            {
                ShowWindow(window, SW_RESTORE);
            }
            SetForegroundWindow(window);
            var clock = Stopwatch.StartNew();
            while (clock.ElapsedMilliseconds < FOREGROUND_WAIT_MS)
            {
                if (GetForegroundWindow() == window)
                {
                    return true;
                }
                Thread.Sleep(20);
            }
            return false;
        }

        public static bool IsForeground(IntPtr window)
        {
            return GetForegroundWindow() == window;
        }

        public static string DescribeForeground()
        {
            IntPtr window = GetForegroundWindow();
            if (window == IntPtr.Zero)
            {
                return "no foreground window (the desktop may be locked)";
            }
            return ReadClassName(window) + " \"" + ReadTitle(window) + "\"";
        }

        public static bool IsWindowAt(IntPtr window, int x, int y)
        {
            IntPtr under = WindowFromPoint(new NativePoint { X = x, Y = y });
            return under != IntPtr.Zero && GetAncestor(under, GA_ROOT) == window;
        }

        public static void RequestClose(IntPtr window)
        {
            PostMessage(window, WM_CLOSE, IntPtr.Zero, IntPtr.Zero);
        }

        public static int[] ReadCursor()
        {
            NativePoint point;
            GetCursorPos(out point);
            return new[] { point.X, point.Y };
        }

        public static string PutCursor(IntPtr window, int x, int y)
        {
            string refusal = FindInputRefusal(window, x, y);
            if (refusal != null)
            {
                return refusal;
            }
            SetCursorPos(x, y);
            return null;
        }

        public static void RestoreCursor(int[] position)
        {
            SetCursorPos(position[0], position[1]);
        }

        public static ScreenImage CaptureScreen(int left, int top, int width, int height)
        {
            var image = new ScreenImage { Left = left, Top = top, Width = width, Height = height, Pixels = new int[width * height] };
            IntPtr screen = GetDC(IntPtr.Zero);
            IntPtr memory = CreateCompatibleDC(screen);
            IntPtr bitmap = CreateCompatibleBitmap(screen, width, height);
            IntPtr previous = SelectObject(memory, bitmap);
            BitBlt(memory, 0, 0, width, height, screen, left, top, SRCCOPY);
            SelectObject(memory, previous);
            var header = new BitmapInfoHeader
            {
                Size = (uint)Marshal.SizeOf(typeof(BitmapInfoHeader)),
                Width = width,
                Height = -height,
                Planes = 1,
                BitCount = 32,
            };
            GetDIBits(memory, bitmap, 0, (uint)height, image.Pixels, ref header, 0);
            DeleteObject(bitmap);
            DeleteDC(memory);
            ReleaseDC(IntPtr.Zero, screen);
            return image;
        }

        public static ScreenRect[] FindColorBlobs(ScreenImage image, int rgb, int tolerance)
        {
            var blobs = new List<ScreenRect>();
            var seen = new bool[image.Pixels.Length];
            var pending = new Stack<int>();
            for (int start = 0; start < image.Pixels.Length; start++)
            {
                if (seen[start] || !IsNear(image.Pixels[start], rgb, tolerance))
                {
                    continue;
                }
                int minX = image.Width, minY = image.Height, maxX = -1, maxY = -1;
                seen[start] = true;
                pending.Push(start);
                while (pending.Count > 0)
                {
                    int index = pending.Pop();
                    int x = index % image.Width;
                    int y = index / image.Width;
                    minX = Math.Min(minX, x);
                    maxX = Math.Max(maxX, x);
                    minY = Math.Min(minY, y);
                    maxY = Math.Max(maxY, y);
                    VisitNeighbor(image, seen, pending, rgb, tolerance, x - 1, y);
                    VisitNeighbor(image, seen, pending, rgb, tolerance, x + 1, y);
                    VisitNeighbor(image, seen, pending, rgb, tolerance, x, y - 1);
                    VisitNeighbor(image, seen, pending, rgb, tolerance, x, y + 1);
                }
                blobs.Add(new ScreenRect(image.Left + minX, image.Top + minY, maxX - minX + 1, maxY - minY + 1));
            }
            return blobs.ToArray();
        }

        public static int FindFirstRowOfColors(ScreenImage image, int x, int fromY, int[] colors, int tolerance)
        {
            for (int y = Math.Max(0, fromY); y < image.Height; y++)
            {
                if (IsNearAny(image.Pixels[y * image.Width + x], colors, tolerance))
                {
                    return y;
                }
            }
            return -1;
        }

        public static double ReadFillShare(ScreenImage row, int[] fillColors, int trackColor, int tolerance)
        {
            int fill = 0;
            while (fill < row.Width && IsNearAny(row.Pixels[fill], fillColors, tolerance))
            {
                fill++;
            }
            int end = fill;
            if (end < row.Width && !IsNear(row.Pixels[end], trackColor, tolerance))
            {
                end++;
            }
            while (end < row.Width && IsNear(row.Pixels[end], trackColor, tolerance))
            {
                end++;
            }
            if (end < MIN_TRACK_WIDTH)
            {
                return -1.0;
            }
            return (double)fill / end;
        }

        public static InputRun RunResizeSweep(IntPtr window, int left, int top, int frameWidth, int frameHeight, int minWidth, int maxWidth, int minHeight, int maxHeight, int stepsPerSweep, double intervalMs, double seconds)
        {
            var run = new InputRun();
            var callMs = new List<double>();
            var clock = Stopwatch.StartNew();
            double limitMs = seconds * 1000.0;
            double nextMs = 0.0;
            while (clock.Elapsed.TotalMilliseconds < limitMs)
            {
                WaitUntil(clock, nextMs);
                int phase = (run.Sent + 1) % (2 * stepsPerSweep);
                int position = phase <= stepsPerSweep ? phase : 2 * stepsPerSweep - phase;
                int width = maxWidth - (maxWidth - minWidth) * position / stepsPerSweep;
                int height = maxHeight - (maxHeight - minHeight) * position / stepsPerSweep;
                double startedMs = clock.Elapsed.TotalMilliseconds;
                if (!MoveWindow(window, left, top, width + frameWidth, height + frameHeight, true))
                {
                    run.StopReason = "MoveWindow failed, the window is gone";
                    break;
                }
                callMs.Add(clock.Elapsed.TotalMilliseconds - startedMs);
                run.Sent++;
                nextMs = startedMs + intervalMs;
            }
            run.ElapsedMs = clock.Elapsed.TotalMilliseconds;
            run.CallMs = callMs.ToArray();
            return run;
        }

        public static int[] FindResizeCorner(IntPtr window)
        {
            NativeRect rect;
            GetWindowRect(window, out rect);
            for (int inset = 1; inset <= CORNER_SEARCH_PX; inset++)
            {
                int x = rect.Right - inset;
                int y = rect.Bottom - inset;
                IntPtr packed = new IntPtr((y << 16) | (x & 0xFFFF));
                IntPtr answer;
                if (SendMessageTimeout(window, WM_NCHITTEST, IntPtr.Zero, packed, SMTO_ABORTIFHUNG, HIT_TEST_TIMEOUT_MS, out answer) == IntPtr.Zero)
                {
                    return null;
                }
                if (answer.ToInt64() == HTBOTTOMRIGHT && IsWindowAt(window, x, y))
                {
                    return new[] { x, y };
                }
            }
            return null;
        }

        public static InputRun RunEdgeDrag(IntPtr window, int cornerX, int cornerY, int minWidth, int maxWidth, int minHeight, int maxHeight, int stepsPerSweep, double intervalMs, double seconds, double hoverSettleMs)
        {
            var run = new InputRun();
            int[] cursorBefore = ReadCursor();
            bool isPressed = false;
            var clock = Stopwatch.StartNew();
            try
            {
                run.StopReason = PutCursor(window, cornerX, cornerY);
                if (run.StopReason != null)
                {
                    return run;
                }
                WaitUntil(clock, hoverSettleMs);
                run.StopReason = FindHeldCursorRefusal(window, cornerX, cornerY);
                if (run.StopReason != null)
                {
                    return run;
                }
                SendMouse(MOUSEEVENTF_LEFTDOWN, 0);
                isPressed = true;
                int placedX = cornerX;
                int placedY = cornerY;
                double startMs = clock.Elapsed.TotalMilliseconds;
                double limitMs = startMs + seconds * 1000.0;
                double nextMs = startMs + intervalMs;
                while (nextMs < limitMs)
                {
                    WaitUntil(clock, nextMs);
                    run.StopReason = FindDraggedCursorRefusal(window, placedX, placedY);
                    if (run.StopReason != null)
                    {
                        break;
                    }
                    int phase = (run.Sent + 1) % (2 * stepsPerSweep);
                    int position = phase <= stepsPerSweep ? phase : 2 * stepsPerSweep - phase;
                    placedX = cornerX - (maxWidth - minWidth) * position / stepsPerSweep;
                    placedY = cornerY - (maxHeight - minHeight) * position / stepsPerSweep;
                    SendAbsoluteMove(placedX, placedY);
                    run.Sent++;
                    nextMs += intervalMs;
                }
                run.ElapsedMs = clock.Elapsed.TotalMilliseconds - startMs;
            }
            finally
            {
                if (isPressed)
                {
                    SendMouse(MOUSEEVENTF_LEFTUP, 0);
                }
                RestoreCursor(cursorBefore);
            }
            return run;
        }

        public static ScreenRect FindChangedRect(ScreenImage before, ScreenImage after, int tolerance)
        {
            int minX = before.Width, minY = before.Height, maxX = -1, maxY = -1;
            for (int y = 0; y < before.Height; y++)
            {
                for (int x = 0; x < before.Width; x++)
                {
                    int index = y * before.Width + x;
                    if (IsNear(before.Pixels[index], after.Pixels[index], tolerance))
                    {
                        continue;
                    }
                    minX = Math.Min(minX, x);
                    maxX = Math.Max(maxX, x);
                    minY = Math.Min(minY, y);
                    maxY = Math.Max(maxY, y);
                }
            }
            if (maxX < 0)
            {
                return new ScreenRect(before.Left, before.Top, 0, 0);
            }
            return new ScreenRect(before.Left + minX, before.Top + minY, maxX - minX + 1, maxY - minY + 1);
        }

        public static ChangeSearch FindChangeOfOneClick(IntPtr window, int x, int y, ScreenRect band, double settleMs, double holdMs, double afterMs)
        {
            var search = new ChangeSearch();
            int[] cursorBefore = ReadCursor();
            var clock = Stopwatch.StartNew();
            try
            {
                search.StopReason = PutCursor(window, x, y);
                if (search.StopReason != null)
                {
                    return search;
                }
                WaitUntil(clock, settleMs);
                ScreenImage before = CaptureScreen(band.X, band.Y, band.Width, band.Height);
                search.StopReason = FindHeldCursorRefusal(window, x, y);
                if (search.StopReason != null)
                {
                    return search;
                }
                double pressAtMs = clock.Elapsed.TotalMilliseconds;
                SendMouse(MOUSEEVENTF_LEFTDOWN, 0);
                WaitUntil(clock, pressAtMs + holdMs);
                SendMouse(MOUSEEVENTF_LEFTUP, 0);
                WaitUntil(clock, pressAtMs + afterMs);
                search.StopReason = FindHeldCursorRefusal(window, x, y);
                if (search.StopReason != null)
                {
                    return search;
                }
                ScreenImage after = CaptureScreen(band.X, band.Y, band.Width, band.Height);
                search.Changed = FindChangedRect(before, after, 0);
            }
            finally
            {
                RestoreCursor(cursorBefore);
            }
            return search;
        }

        public static ScreenChangeRun RunClicksWatchingScreen(IntPtr window, int x, int y, int count, double settleMs, double holdMs, double intervalMs, ScreenRect watched, double leadMs, double watchMs)
        {
            var run = new ScreenChangeRun
            {
                PressMs = new double[count],
                ReleaseMs = new double[count],
                ChangeMs = new double[count],
                BeforeChangeMs = new double[count],
            };
            for (int index = 0; index < count; index++)
            {
                run.ChangeMs[index] = -1.0;
                run.BeforeChangeMs[index] = -1.0;
            }
            var captureMs = new List<double>();
            var sampleIntervalMs = new List<double>();
            int[] cursorBefore = ReadCursor();
            int clicksToWatch = count;
            var clock = Stopwatch.StartNew();
            var watcher = new Thread(() =>
            {
                using (var grabber = new ScreenGrabber(watched.Width, watched.Height))
                {
                    for (int index = 0; index < Volatile.Read(ref clicksToWatch); index++)
                    {
                        double pressAtMs = settleMs + index * intervalMs;
                        WaitUntil(clock, pressAtMs - leadMs);
                        if (index >= Volatile.Read(ref clicksToWatch))
                        {
                            break;
                        }
                        int[] baseline = null;
                        double lastMidMs = -1.0;
                        while (clock.Elapsed.TotalMilliseconds < pressAtMs + holdMs + watchMs)
                        {
                            double startedMs = clock.Elapsed.TotalMilliseconds;
                            int[] pixels = grabber.Capture(watched.X, watched.Y);
                            double endedMs = clock.Elapsed.TotalMilliseconds;
                            double midMs = (startedMs + endedMs) / 2.0;
                            captureMs.Add(endedMs - startedMs);
                            if (lastMidMs >= 0.0)
                            {
                                sampleIntervalMs.Add(midMs - lastMidMs);
                            }
                            if (baseline == null)
                            {
                                baseline = pixels;
                            }
                            else if (!HasSamePixels(baseline, pixels))
                            {
                                run.ChangeMs[index] = midMs;
                                run.BeforeChangeMs[index] = lastMidMs;
                                break;
                            }
                            lastMidMs = midMs;
                        }
                    }
                }
            });
            watcher.IsBackground = true;
            watcher.Start();
            try
            {
                run.StopReason = PutCursor(window, x, y);
                for (int index = 0; index < count && run.StopReason == null; index++)
                {
                    double pressAtMs = settleMs + index * intervalMs;
                    WaitUntil(clock, pressAtMs);
                    run.StopReason = FindHeldCursorRefusal(window, x, y);
                    if (run.StopReason != null)
                    {
                        break;
                    }
                    SendMouse(MOUSEEVENTF_LEFTDOWN, 0);
                    run.PressMs[index] = clock.Elapsed.TotalMilliseconds;
                    WaitUntil(clock, pressAtMs + holdMs);
                    SendMouse(MOUSEEVENTF_LEFTUP, 0);
                    run.ReleaseMs[index] = clock.Elapsed.TotalMilliseconds;
                    run.Sent++;
                }
                WaitUntil(clock, clock.Elapsed.TotalMilliseconds + intervalMs);
            }
            finally
            {
                Volatile.Write(ref clicksToWatch, run.Sent);
                RestoreCursor(cursorBefore);
                watcher.Join();
            }
            run.ElapsedMs = clock.Elapsed.TotalMilliseconds;
            run.CaptureMs = captureMs.ToArray();
            run.SampleIntervalMs = sampleIntervalMs.ToArray();
            return run;
        }

        public static InputRun RunWheel(IntPtr window, int x, int y, int notchDelta, double notchesPerSecond, double seconds)
        {
            var run = new InputRun();
            int[] cursorBefore = ReadCursor();
            var clock = Stopwatch.StartNew();
            double limitMs = seconds * 1000.0;
            double intervalMs = 1000.0 / notchesPerSecond;
            try
            {
                run.StopReason = PutCursor(window, x, y);
                while (run.StopReason == null && clock.Elapsed.TotalMilliseconds < limitMs)
                {
                    WaitUntil(clock, run.Sent * intervalMs);
                    run.StopReason = FindHeldCursorRefusal(window, x, y);
                    if (run.StopReason == null)
                    {
                        SendMouse(MOUSEEVENTF_WHEEL, notchDelta);
                        run.Sent++;
                    }
                }
            }
            finally
            {
                RestoreCursor(cursorBefore);
            }
            run.ElapsedMs = clock.Elapsed.TotalMilliseconds;
            return run;
        }

        public static InputRun RunCursorPath(IntPtr window, int[] xs, int[] ys, double intervalMs)
        {
            var run = new InputRun();
            int[] cursorBefore = ReadCursor();
            var clock = Stopwatch.StartNew();
            try
            {
                for (int index = 0; index < xs.Length && run.StopReason == null; index++)
                {
                    WaitUntil(clock, index * intervalMs);
                    if (index > 0)
                    {
                        run.StopReason = FindHeldCursorRefusal(window, xs[index - 1], ys[index - 1]);
                    }
                    if (run.StopReason == null)
                    {
                        run.StopReason = PutCursor(window, xs[index], ys[index]);
                    }
                    if (run.StopReason == null)
                    {
                        run.Sent++;
                    }
                }
            }
            finally
            {
                RestoreCursor(cursorBefore);
            }
            run.ElapsedMs = clock.Elapsed.TotalMilliseconds;
            return run;
        }

        public static InputRun RunClicks(IntPtr window, int x, int y, int count, double settleMs, double holdMs, double intervalMs)
        {
            var run = new InputRun();
            int[] cursorBefore = ReadCursor();
            var clock = Stopwatch.StartNew();
            try
            {
                run.StopReason = PutCursor(window, x, y);
                for (int index = 0; index < count && run.StopReason == null; index++)
                {
                    double pressAtMs = settleMs + index * intervalMs;
                    WaitUntil(clock, pressAtMs);
                    run.StopReason = FindHeldCursorRefusal(window, x, y);
                    if (run.StopReason != null)
                    {
                        break;
                    }
                    SendMouse(MOUSEEVENTF_LEFTDOWN, 0);
                    WaitUntil(clock, pressAtMs + holdMs);
                    SendMouse(MOUSEEVENTF_LEFTUP, 0);
                    run.Sent++;
                }
                WaitUntil(clock, clock.Elapsed.TotalMilliseconds + intervalMs);
            }
            finally
            {
                RestoreCursor(cursorBefore);
            }
            run.ElapsedMs = clock.Elapsed.TotalMilliseconds;
            return run;
        }

        static string FindInputRefusal(IntPtr window, int x, int y)
        {
            if (GetForegroundWindow() != window)
            {
                return "the foreground window is " + DescribeForeground();
            }
            if (!IsWindowAt(window, x, y))
            {
                return "another window covers the point " + x + "," + y;
            }
            return null;
        }

        internal static IntPtr GetScreenContext()
        {
            return GetDC(IntPtr.Zero);
        }

        internal static IntPtr CreateMemoryContext(IntPtr screen)
        {
            return CreateCompatibleDC(screen);
        }

        internal static IntPtr CreateScreenBitmap(IntPtr screen, int width, int height)
        {
            return CreateCompatibleBitmap(screen, width, height);
        }

        internal static IntPtr SelectIntoContext(IntPtr context, IntPtr item)
        {
            return SelectObject(context, item);
        }

        internal static int[] CopyScreenPixels(IntPtr screen, IntPtr memory, IntPtr bitmap, IntPtr previous, int left, int top, int width, int height)
        {
            BitBlt(memory, 0, 0, width, height, screen, left, top, SRCCOPY);
            SelectObject(memory, previous);
            var header = new BitmapInfoHeader
            {
                Size = (uint)Marshal.SizeOf(typeof(BitmapInfoHeader)),
                Width = width,
                Height = -height,
                Planes = 1,
                BitCount = 32,
            };
            var pixels = new int[width * height];
            GetDIBits(memory, bitmap, 0, (uint)height, pixels, ref header, 0);
            SelectObject(memory, bitmap);
            return pixels;
        }

        internal static void ReleaseGrabber(IntPtr screen, IntPtr memory, IntPtr bitmap, IntPtr previous)
        {
            SelectObject(memory, previous);
            DeleteObject(bitmap);
            DeleteDC(memory);
            ReleaseDC(IntPtr.Zero, screen);
        }

        static string FindDraggedCursorRefusal(IntPtr window, int x, int y)
        {
            int[] cursor = ReadCursor();
            if (Math.Abs(cursor[0] - x) > ABSOLUTE_MOVE_SLACK_PX || Math.Abs(cursor[1] - y) > ABSOLUTE_MOVE_SLACK_PX)
            {
                return "the cursor left " + x + "," + y + " for " + cursor[0] + "," + cursor[1];
            }
            if (GetForegroundWindow() != window)
            {
                return "the foreground window is " + DescribeForeground();
            }
            return null;
        }

        static void SendAbsoluteMove(int x, int y)
        {
            int left = GetSystemMetrics(SM_XVIRTUALSCREEN);
            int top = GetSystemMetrics(SM_YVIRTUALSCREEN);
            int width = GetSystemMetrics(SM_CXVIRTUALSCREEN);
            int height = GetSystemMetrics(SM_CYVIRTUALSCREEN);
            int dx = (int)(((long)(x - left) * ABSOLUTE_RANGE + width - 1) / width);
            int dy = (int)(((long)(y - top) * ABSOLUTE_RANGE + height - 1) / height);
            var move = new MouseInput { Dx = dx, Dy = dy, Flags = MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK };
            var inputs = new[] { new Input { Type = INPUT_MOUSE, Mouse = move } };
            SendInput(1, inputs, Marshal.SizeOf(typeof(Input)));
        }

        static bool HasSamePixels(int[] first, int[] second)
        {
            for (int index = 0; index < first.Length; index++)
            {
                if (first[index] != second[index])
                {
                    return false;
                }
            }
            return true;
        }

        static string FindHeldCursorRefusal(IntPtr window, int x, int y)
        {
            int[] cursor = ReadCursor();
            if (cursor[0] != x || cursor[1] != y)
            {
                return "the cursor left " + x + "," + y + " for " + cursor[0] + "," + cursor[1];
            }
            return FindInputRefusal(window, x, y);
        }

        static void SendMouse(uint flags, int data)
        {
            var inputs = new[] { new Input { Type = INPUT_MOUSE, Mouse = new MouseInput { MouseData = data, Flags = flags } } };
            SendInput(1, inputs, Marshal.SizeOf(typeof(Input)));
        }

        // Sleep(1) of a process with no visible window can last a whole 15.6 ms tick, a high resolution timer does not
        internal static void WaitUntil(Stopwatch clock, double targetMs)
        {
            double sleepMs = targetMs - clock.Elapsed.TotalMilliseconds - SPIN_BELOW_MS;
            if (sleepMs > 0.0)
            {
                IntPtr timer = CreateWaitableTimerEx(IntPtr.Zero, null, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS);
                long dueIn100ns = -(long)(sleepMs * 10000.0);
                SetWaitableTimer(timer, ref dueIn100ns, 0, IntPtr.Zero, IntPtr.Zero, false);
                WaitForSingleObject(timer, INFINITE);
                CloseHandle(timer);
            }
            while (clock.Elapsed.TotalMilliseconds < targetMs)
            {
                Thread.SpinWait(50);
            }
        }

        static bool IsNearAny(int pixel, int[] colors, int tolerance)
        {
            foreach (int color in colors)
            {
                if (IsNear(pixel, color, tolerance))
                {
                    return true;
                }
            }
            return false;
        }

        static bool IsNear(int pixel, int rgb, int tolerance)
        {
            int red = Math.Abs(((pixel >> 16) & 0xFF) - ((rgb >> 16) & 0xFF));
            int green = Math.Abs(((pixel >> 8) & 0xFF) - ((rgb >> 8) & 0xFF));
            int blue = Math.Abs((pixel & 0xFF) - (rgb & 0xFF));
            return red <= tolerance && green <= tolerance && blue <= tolerance;
        }

        static void VisitNeighbor(ScreenImage image, bool[] seen, Stack<int> pending, int rgb, int tolerance, int x, int y)
        {
            if (x < 0 || y < 0 || x >= image.Width || y >= image.Height)
            {
                return;
            }
            int index = y * image.Width + x;
            if (seen[index] || !IsNear(image.Pixels[index], rgb, tolerance))
            {
                return;
            }
            seen[index] = true;
            pending.Push(index);
        }

        delegate bool EnumWindowsCallback(IntPtr window, IntPtr parameter);

        [StructLayout(LayoutKind.Sequential)]
        struct NativeRect
        {
            public int Left;
            public int Top;
            public int Right;
            public int Bottom;
        }

        [StructLayout(LayoutKind.Sequential)]
        struct NativePoint
        {
            public int X;
            public int Y;
        }

        [StructLayout(LayoutKind.Sequential)]
        struct MouseInput
        {
            public int Dx;
            public int Dy;
            public int MouseData;
            public uint Flags;
            public uint Time;
            public IntPtr ExtraInfo;
        }

        [StructLayout(LayoutKind.Sequential)]
        struct Input
        {
            public uint Type;
            public MouseInput Mouse;
        }

        [StructLayout(LayoutKind.Sequential)]
        struct BitmapInfoHeader
        {
            public uint Size;
            public int Width;
            public int Height;
            public ushort Planes;
            public ushort BitCount;
            public uint Compression;
            public uint SizeImage;
            public int XPelsPerMeter;
            public int YPelsPerMeter;
            public uint ClrUsed;
            public uint ClrImportant;
        }

        [DllImport("user32.dll")]
        static extern bool SetProcessDpiAwarenessContext(IntPtr context);

        [DllImport("user32.dll")]
        static extern bool EnumWindows(EnumWindowsCallback callback, IntPtr parameter);

        [DllImport("user32.dll")]
        static extern uint GetWindowThreadProcessId(IntPtr window, out uint processId);

        [DllImport("user32.dll")]
        static extern bool IsWindowVisible(IntPtr window);

        [DllImport("user32.dll")]
        static extern bool IsIconic(IntPtr window);

        [DllImport("user32.dll")]
        static extern IntPtr GetWindow(IntPtr window, uint relation);

        [DllImport("user32.dll", CharSet = CharSet.Unicode)]
        static extern int GetWindowTextLength(IntPtr window);

        [DllImport("user32.dll", CharSet = CharSet.Unicode)]
        static extern int GetClassName(IntPtr window, StringBuilder name, int capacity);

        [DllImport("user32.dll", CharSet = CharSet.Unicode)]
        static extern int GetWindowText(IntPtr window, StringBuilder title, int capacity);

        [DllImport("user32.dll", CharSet = CharSet.Unicode)]
        static extern IntPtr FindWindowEx(IntPtr parent, IntPtr after, string className, string title);

        [DllImport("user32.dll")]
        static extern bool GetWindowRect(IntPtr window, out NativeRect rect);

        [DllImport("user32.dll")]
        static extern bool GetClientRect(IntPtr window, out NativeRect rect);

        [DllImport("user32.dll")]
        static extern bool ClientToScreen(IntPtr window, ref NativePoint point);

        [DllImport("user32.dll")]
        static extern bool MoveWindow(IntPtr window, int x, int y, int width, int height, bool repaint);

        [DllImport("user32.dll")]
        static extern bool ShowWindow(IntPtr window, int command);

        [DllImport("user32.dll")]
        static extern bool SetForegroundWindow(IntPtr window);

        [DllImport("user32.dll")]
        static extern IntPtr GetForegroundWindow();

        [DllImport("user32.dll")]
        static extern IntPtr WindowFromPoint(NativePoint point);

        [DllImport("user32.dll")]
        static extern IntPtr GetAncestor(IntPtr window, uint flags);

        [DllImport("user32.dll")]
        static extern bool PostMessage(IntPtr window, uint message, IntPtr wide, IntPtr packed);

        [DllImport("user32.dll")]
        static extern bool GetCursorPos(out NativePoint point);

        [DllImport("user32.dll")]
        static extern bool SetCursorPos(int x, int y);

        [DllImport("user32.dll")]
        static extern uint SendInput(uint count, Input[] inputs, int size);

        [DllImport("user32.dll")]
        static extern uint GetDpiForSystem();

        [DllImport("user32.dll")]
        static extern int GetSystemMetrics(int index);

        [DllImport("user32.dll")]
        static extern IntPtr SendMessageTimeout(IntPtr window, uint message, IntPtr wide, IntPtr packed, uint flags, uint timeoutMs, out IntPtr result);

        [DllImport("user32.dll")]
        static extern IntPtr GetDC(IntPtr window);

        [DllImport("user32.dll")]
        static extern int ReleaseDC(IntPtr window, IntPtr context);

        [DllImport("gdi32.dll")]
        static extern int GetDeviceCaps(IntPtr context, int index);

        [DllImport("gdi32.dll")]
        static extern IntPtr CreateCompatibleDC(IntPtr context);

        [DllImport("gdi32.dll")]
        static extern IntPtr CreateCompatibleBitmap(IntPtr context, int width, int height);

        [DllImport("gdi32.dll")]
        static extern IntPtr SelectObject(IntPtr context, IntPtr item);

        [DllImport("gdi32.dll")]
        static extern bool BitBlt(IntPtr target, int x, int y, int width, int height, IntPtr source, int sourceX, int sourceY, uint operation);

        [DllImport("gdi32.dll")]
        static extern int GetDIBits(IntPtr context, IntPtr bitmap, uint firstLine, uint lineCount, int[] pixels, ref BitmapInfoHeader header, uint usage);

        [DllImport("gdi32.dll")]
        static extern bool DeleteObject(IntPtr item);

        [DllImport("gdi32.dll")]
        static extern bool DeleteDC(IntPtr context);

        [DllImport("kernel32.dll", CharSet = CharSet.Unicode)]
        static extern IntPtr CreateWaitableTimerEx(IntPtr attributes, string name, uint flags, uint access);

        [DllImport("kernel32.dll")]
        static extern bool SetWaitableTimer(IntPtr timer, ref long dueTime, int period, IntPtr completion, IntPtr argument, bool resume);

        [DllImport("kernel32.dll")]
        static extern uint WaitForSingleObject(IntPtr handle, uint milliseconds);

        [DllImport("kernel32.dll")]
        static extern bool CloseHandle(IntPtr handle);
    }
}
