using System;
using System.IO;
using System.Security.Cryptography;
using System.Text.Json;
using System.Threading;
using System.Threading.Tasks;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Media;
using System.Windows.Media.Imaging;
using System.Windows.Threading;
using E1Local;

internal static class Smoke
{
    private static void Require(bool ok)
    {
        if (!ok) throw new InvalidOperationException("Windows host smoke assertion failed");
    }

    [STAThread]
    public static int Main(string[] args)
    {
        var application = new Application { ShutdownMode = ShutdownMode.OnExplicitShutdown };
        application.Startup += async (_, _) =>
        {
            try
            {
                var native = new Native();
                Snapshot initial = native.Execute(new { op = "snapshot" });
                Require(!initial.Microphone.Armed && !initial.Keys.Active && !initial.Archive.Active);
                foreach (var invalid in new object[] {
                    new { op = "refresh", setup = "unpaired" },
                    new { op = "usbApply", operation = "install", confirmation = "stale", confirmed = true },
                    new { op = "micStart", setup = "unpaired", confirmed = false },
                    new { op = "keysOn", setup = "unpaired", profile = new Bindings(), confirmed = false },
                    new { op = "sync", setup = "unpaired", directory = Path.GetTempPath(), revision = 1, ids = new[] { 1 } }
                })
                {
                    try { native.Execute(invalid); throw new Exception("Unsafe command accepted"); }
                    catch (DeviceError) { }
                }
                Require(!native.ReadStatus().Busy);
                Require(!native.ReadStatus().InputsBlocked);
                native.Send(Command.SuspendInputs);
                Require(native.ReadStatus().InputsBlocked);
                native.Send(Command.ResumeInputs);
                Require(!native.ReadStatus().InputsBlocked);
                try
                {
                    Native.ValidateStatus("""{"abi":42,"capabilities":["diagnose"]}""");
                    throw new InvalidOperationException("ABI mismatch accepted");
                }
                catch (InvalidDataException) { }

                int notifications = 0;
                native.Watch(() => Interlocked.Increment(ref notifications));
                var localCheck = await Task.Run(native.Diagnose);
                Require(localCheck.Items.Count >= 8 && notifications == 2);
                native.Watch(null);

                var demo = initial with {
                    Pairing = new Pairing("ready","已配对","synthetic"),
                    Revision = 123,
                    Connection = new Connection("connected","已验证 E1 身份，读取 2 条录音。",
                        new DeviceList(2, 78, 12_300_000_000, 1234,
                        [
                            new Recording(1,"周一项目讨论.mp3","2026-12-21 09:30",1270,true,true,true,10500000),
                            new Recording(2,"读书笔记.mp3","2026-12-22 18:20",194,true,true,true,2650000)
                        ]), "E1 时间偏慢，与电脑相差超过 24 小时。已跳过自动校时。", true)
                };
                int refreshes = 0;
                var home = new MainWindow(() => localCheck, "本机运行时已就绪", cmd => {
                    if (Wire.Encode(cmd).Contains("\"refresh\""))
                    {
                        Interlocked.Increment(ref refreshes);
                        return demo;
                    }
                    return demo with { Connection = null, Revision = null };
                }, new Preferences { ClockSetup = "synthetic" });
                home.Show();
                await home.OpenWorkspace();
                Require(home.BatteryValue.Text == "78%" && home.SpaceValue.Text == "12.3 GB");
                Require(home.ClockHint.Text.Contains("24 小时") && home.UndoClock.IsEnabled);
                Require(home.Recordings.Items.Count == 2 && refreshes == 1);
                home.Search.Text = "读书";
                Require(home.Recordings.Items.Count == 1);
                home.Search.Text = "";
                Require(home.VolumeUp.Content.ToString() == "未设置" && !home.ResetKeys.IsEnabled);
                foreach (var page in new[] {home.DeviceTab, home.LibraryTab, home.InputTab})
                {
                    home.Pages.SelectedItem = page;
                    home.UpdateLayout();
                    if (page == home.LibraryTab) CheckLibraryColumns(home.Recordings, false);
                    // WPF schedules star-column distribution after the tab's first measure.
                    await Dispatcher.Yield(DispatcherPriority.ContextIdle);
                    if (page == home.LibraryTab) CheckLibraryColumns(home.Recordings, true);
                    if (args.Length > 0)
                        foreach (int dpi in new[] { 96, 144, 192 }) Capture(home,args[0],page.Name,dpi);
                }
                home.Width = home.MinWidth;
                home.Height = 570;
                home.Pages.SelectedItem = home.LibraryTab;
                await Dispatcher.Yield(DispatcherPriority.ContextIdle);
                CheckLibraryColumns(home.Recordings,true);
                home.InputStateChanged(true);
                Require(home.BatteryValue.Text != "78%" && !home.UndoClock.IsEnabled);
                await home.Resume();
                Require(home.BatteryValue.Text == "78%" && refreshes == 2);
                home.Close();
                await CheckCancel(localCheck,demo,quitting:false);
                await CheckCancel(localCheck,demo,quitting:true);
                var maintenance = new MainWindow(() => localCheck, "可用", _ => initial with {
                    Usb = initial.Usb with { State="ready", AllowedActions=["resume","disable","cleanup-tls"], ConfirmationId="test",
                        Plan = new Plan("synthetic","synthetic",["helper"],"recovery","test") }
                }, new Preferences());
                maintenance.Show();
                await maintenance.OpenWorkspace();
                Require(maintenance.UsbActions.Items.Count == 3 && maintenance.UsbActions.SelectedIndex == -1);
                Require(!maintenance.ApplyUsb.IsEnabled);
                maintenance.UsbActions.SelectedIndex = 1;
                Require(maintenance.ApplyUsb.IsEnabled);
                maintenance.InputStateChanged(true);
                Require(!maintenance.ApplyUsb.IsEnabled && maintenance.UsbActions.SelectedIndex == -1);
                maintenance.Close();

                string[] usb = ["not-detected", "authorization-required", "connected", "unavailable"];
                foreach (var state in usb)
                {
                    int calls = 0;
                    using var resume = new ManualResetEventSlim();
                    var window = new MainWindow(() =>
                    {
                        Interlocked.Increment(ref calls);
                        if (!resume.Wait(TimeSpan.FromSeconds(5))) throw new TimeoutException();
                        return Diagnostics.Decode($$"""
                            {"abi":1,"adb":"{{state}}","wifi":"unpaired","render":"missing","capture":"missing","elapsedMs":152}
                            """);
                    }, "可用");
                    window.Show();
                    window.Pages.SelectedItem = window.DiagnosisTab;
                    Require(!window.HasReport && calls == 0);
                    var check = window.StartCheck();
                    await window.StartCheck();
                    resume.Set();
                    await check;
                    Require(window.HasReport && calls == 1);
                    window.UpdateLayout();
                    Require(window.Results.ScrollableHeight == 0);
                    if (args.Length > 0)
                    {
                        Directory.CreateDirectory(args[0]);
                        foreach (int dpi in new[] { 96, 144, 192 })
                        {
                            Capture(window,args[0],state,dpi);
                        }
                    }
                    window.Close();
                }
                var broken = new MainWindow(() => throw new InvalidDataException("private"), "可用");
                broken.Show();
                await broken.StartCheck();
                Require(!broken.HasReport);
                broken.Close();
                var unavailable = new MainWindow(null, "版本不兼容");
                unavailable.Show();
                await unavailable.StartCheck();
                Require(!unavailable.HasReport);
                unavailable.Close();
                native.Send(Command.Shutdown);
                Require(native.ReadStatus().Closing);
                Console.WriteLine("Native ABI, lifecycle, single-flight diagnosis and WPF render passed.");
                application.Shutdown(0);
            }
            catch (Exception ex)
            {
                Console.Error.WriteLine(ex.GetType().Name + " " + ex.StackTrace);
                application.Shutdown(1);
            }
        };
        return application.Run();
    }

    private static void CheckLibraryColumns(DataGrid grid, bool settled)
    {
        double[] minimum = [180, 160, 80, 96];
        Require(grid.Items.Count == 2 && grid.Columns.Count == minimum.Length);
        double used = 0;
        for (int i = 0; i < minimum.Length; ++i)
        {
            var column = grid.Columns[i];
            Require(column.ActualWidth >= minimum[i]);
            used += column.ActualWidth;
            if (settled)
            {
                Require(column.GetCellContent(grid.Items[0]) is TextBlock cell &&
                    cell.ActualWidth >= minimum[i] - 24 && cell.ActualHeight > 0 &&
                    !string.IsNullOrWhiteSpace(cell.Text));
            }
        }
        if (settled) Require(used >= grid.ActualWidth - 32 && used <= grid.ActualWidth + 1);
    }

    private static async Task Until(Func<bool> condition)
    {
        for (int i = 0; i < 200; ++i)
        {
            if (condition()) return;
            await Task.Delay(25);
        }
        throw new TimeoutException("Timed out waiting for a synthetic UI transition.");
    }

    private static async Task CheckCancel(Diagnostics check, Snapshot demo, bool quitting)
    {
        var temp = Directory.CreateTempSubdirectory("e1-wpf-");
        using var finish = new ManualResetEventSlim();
        MainWindow? view = null;
        try
        {
            var source = Folder.Select(temp.CreateSubdirectory("archive").FullName);
            var target = Folder.Select(temp.CreateSubdirectory("drop").FullName);
            var path = Path.Combine(source.Directory,"done.mp3");
            File.WriteAllText(path,"synthetic recording");
            var file = new SyncedFile(1,path,true,Convert.ToHexString(SHA256.HashData(File.ReadAllBytes(path))));
            var settings = new Preferences { ArchiveSetup="synthetic",Archive=source,Drop=target };
            var job = demo.Archive with { Active=true, RunId=74, TotalCount=2, CompletedCount=1, State="running", Files=[file] };
            int phase = 0, cancelled = 0;
            view = new MainWindow(() => check,"可用", request => {
                using var wire = JsonDocument.Parse(Wire.Encode(request));
                var command = wire.RootElement.GetProperty("command");
                switch (command.GetProperty("op").GetString())
                {
                    case "sync":
                        Require(command.GetProperty("ids").GetArrayLength()==2);
                        Require(command.GetProperty("directory").GetString()!.StartsWith(@"\\?\Volume{",StringComparison.OrdinalIgnoreCase));
                        Volatile.Write(ref phase,1);
                        if (!finish.Wait(TimeSpan.FromSeconds(10))) throw new TimeoutException();
                        Volatile.Write(ref phase,3);
                        // Cancellation races the last completion. Neither completed file should be sent on.
                        return demo with { Archive=job with { Active=false,State="complete" } };
                    case "cancelSync":
                        Require(command.GetProperty("runId").GetUInt64()==74);
                        Interlocked.Increment(ref cancelled);
                        finish.Set();
                        break;
                    case "snapshot" when Volatile.Read(ref phase)==2:
                        return demo with { Archive=job };
                }
                return demo;
            }, settings);
            view.Show();
            view.Pages.SelectedItem = view.LibraryTab;
            await view.OpenWorkspace();
            view.Recordings.SelectAll();
            Require(view.SyncSelected.IsEnabled);
            view.SyncSelected.RaiseEvent(new RoutedEventArgs(Button.ClickEvent));
            await Until(() => Volatile.Read(ref phase)==1);
            Require(view.CancelSync.Visibility==Visibility.Collapsed);
            Volatile.Write(ref phase,2);
            view.Notify();
            await Until(() => view.CancelSync.IsVisible && view.CancelSync.IsEnabled);
            if (quitting)
            {
                view.BeginShutdown();
                finish.Set();
            }
            else view.CancelSync.RaiseEvent(new RoutedEventArgs(Button.ClickEvent));
            await Until(() => !view.WritingFiles && (quitting || view.RefreshLibrary.IsEnabled));
            Require(cancelled==(quitting ? 0 : 1) && view.LibraryHint.Text.Contains("跳过投递"));
            Require(File.Exists(path) && Directory.GetFiles(target.Directory).Length==0);
        }
        finally
        {
            finish.Set();
            view?.Close();
            temp.Delete(true);
        }
    }

    private static void Capture(MainWindow window, string folder, string state, int dpi)
    {
        Directory.CreateDirectory(folder);
        var client = window.ClientArea;
        var image = new RenderTargetBitmap((int)Math.Ceiling(client.ActualWidth * dpi / 96),
            (int)Math.Ceiling(client.ActualHeight * dpi / 96), dpi, dpi, PixelFormats.Pbgra32);
        image.Render(client);
        var encoder = new PngBitmapEncoder();
        encoder.Frames.Add(BitmapFrame.Create(image));
        using var file = File.Create(Path.Combine(folder, $"{state}-{dpi}.png"));
        encoder.Save(file);
        Require(file.Length > 8000);
    }
}
