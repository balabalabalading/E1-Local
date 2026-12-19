using System;
using System.IO;
using System.Threading;
using System.Threading.Tasks;
using System.Windows;
using System.Windows.Media;
using System.Windows.Media.Imaging;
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
                            var client = window.ClientArea;
                            var image = new RenderTargetBitmap((int)Math.Ceiling(client.ActualWidth * dpi / 96),
                                (int)Math.Ceiling(client.ActualHeight * dpi / 96), dpi, dpi, PixelFormats.Pbgra32);
                            image.Render(client);
                            var encoder = new PngBitmapEncoder();
                            encoder.Frames.Add(BitmapFrame.Create(image));
                            using var file = File.Create(Path.Combine(args[0], $"{state}-{dpi}.png"));
                            encoder.Save(file);
                            Require(file.Length > 8000);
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
}
