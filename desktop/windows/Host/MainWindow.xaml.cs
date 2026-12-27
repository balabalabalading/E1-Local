using Microsoft.Win32;
using System;
using System.IO;
using System.Threading.Tasks;
using System.Windows;
using System.Windows.Controls;

namespace E1Local;

public partial class MainWindow : Window
{
    private static readonly Version Version = typeof(MainWindow).Assembly.GetName().Version!;
    private Func<Diagnostics>? diagnose;
    private Diagnostics? report;
    private bool checking;
    private bool closed;
    internal bool HasReport => report is not null;

    internal MainWindow(Func<Diagnostics>? diagnose, string label, Func<object, Snapshot>? execute = null,
                        Preferences? settings = null)
    {
        InitializeComponent();
        this.diagnose = diagnose;
        RuntimeLabel.Text = label;
        VersionLabel.Text = $"版本 {Version.ToString(3)}    ·    x64    ·    开发预览";
        BindWorkspace(execute, settings);
        Closed += (_, _) => { closed = true; StopWorkspace(); };
        if (diagnose is null) Disconnect();
    }

    internal void SetBusy(bool busy) => Run.IsEnabled = !checking && !busy && diagnose != null;

    internal void Disconnect()
    {
        diagnose = null;
        StopWorkspace();
        Pages.SelectedItem = DiagnosisTab;
        report = null;
        Run.IsEnabled = Export.IsEnabled = false;
        Empty.Visibility = Visibility.Visible;
        Results.Visibility = Visibility.Collapsed;
        Hint.Text = "无法启动设备诊断";
        Explanation.Text = "请检查应用和运行时是否来自同一份安装包。";
        Progress.Text = "运行时不可用";
    }

    private async void OnRun(object sender, RoutedEventArgs e) => await StartCheck();

    internal async Task StartCheck()
    {
        if (checking || diagnose is null || !Run.IsEnabled || closed) return;
        checking = true;
        UpdateControls();
        Run.IsEnabled = Export.IsEnabled = false;
        report = null;
        Results.Visibility = Visibility.Collapsed;
        Empty.Visibility = Visibility.Visible;
        Hint.Text = "正在检查连接和音频配置…";
        Explanation.Text = "只读检查通常需要几秒钟，请保持设备连接。";
        Progress.Text = "正在诊断";
        try
        {
            var next = await Task.Run(diagnose);
            if (closed || diagnose is null) return;
            Checks.ItemsSource = next.Items;
            Results.ScrollToHome();
            Empty.Visibility = Visibility.Collapsed;
            Results.Visibility = Visibility.Visible;
            report = next;
            Progress.Text = "诊断已完成，可预览报告";
            Export.IsEnabled = true;
            Run.Content = "重新诊断";
        }
        catch (Exception)
        {
            if (closed || diagnose is null) return;
            Hint.Text = "这次检查未能完成";
            Explanation.Text = "请等待其他设备操作结束后重试。";
            Progress.Text = "未生成报告";
        }
        finally
        {
            checking = false;
            if (!closed) { UpdateControls(); Schedule(); }
        }
    }

    private void OnExport(object sender, RoutedEventArgs e)
    {
        if (report is null || checking) return;
        var data = report.Export(Environment.OSVersion.Version, Version);
        var preview = new Window
        {
            Title = "预览脱敏报告", Owner = this, Width = 530, Height = 520,
            MinWidth = 390, MinHeight = 300, WindowStartupLocation = WindowStartupLocation.CenterOwner
        };
        var panel = new DockPanel { Margin = new Thickness(18) };
        var note = new TextBlock
        {
            Text = "下方是将保存的完整内容。只保存在你选择的位置，不会上传。",
            TextWrapping = TextWrapping.Wrap, Margin = new Thickness(0, 0, 0, 14)
        };
        DockPanel.SetDock(note, Dock.Top);
        panel.Children.Add(note);
        var buttons = new StackPanel { Orientation = Orientation.Horizontal, HorizontalAlignment = HorizontalAlignment.Right };
        var cancel = new Button { Content = "取消", IsCancel = true, Padding = new Thickness(16, 6, 16, 6) };
        var save = new Button { Content = "另存为…", Padding = cancel.Padding, Margin = new Thickness(10, 0, 0, 0) };
        save.Click += (_, _) =>
        {
            var picker = new SaveFileDialog
            {
                FileName = "E1-diagnostics.json", DefaultExt = ".json", Filter = "JSON (*.json)|*.json",
                OverwritePrompt = false
            };
            if (picker.ShowDialog(preview) != true) return;
            try
            {
                using (var stream = new FileStream(picker.FileName, FileMode.CreateNew, FileAccess.Write, FileShare.None))
                using (var writer = new StreamWriter(stream)) writer.Write(data);
                preview.DialogResult = true;
                Progress.Text = "报告已保存到本机";
            }
            catch (Exception error) when (error is IOException or UnauthorizedAccessException)
            {
                MessageBox.Show(preview, "无法新建文件。请使用未被占用的文件名，并确认目录可写。", "保存失败");
            }
        };
        buttons.Children.Add(cancel);
        buttons.Children.Add(save);
        DockPanel.SetDock(buttons, Dock.Bottom);
        panel.Children.Add(buttons);
        panel.Children.Add(new TextBox
        {
            Text = data, IsReadOnly = true, FontFamily = new System.Windows.Media.FontFamily("Consolas"),
            FontSize = 14, Padding = new Thickness(10), Margin = new Thickness(0, 0, 0, 14),
            VerticalScrollBarVisibility = ScrollBarVisibility.Auto, HorizontalScrollBarVisibility = ScrollBarVisibility.Auto
        });
        preview.Content = panel;
        preview.ShowDialog();
    }
}
