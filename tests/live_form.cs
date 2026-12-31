using System;using System.Drawing;using System.IO;using System.Windows.Forms;
static class P{[STAThread]static void Main(string[] a){
 string title=a[0];int life=int.Parse(a[1]);string log=a[2];
 var f=new Form{Text=title,Size=new Size(800,560),StartPosition=FormStartPosition.Manual,Location=new Point(300+int.Parse(a[3]),150)};
 Action<string> w=s=>{File.AppendAllText(log,(DateTime.UtcNow-new DateTime(1970,1,1)).TotalMilliseconds.ToString("F0")+" "+title+" "+s+"\n");};
 var st=new Label{Text="Status: idle",Location=new Point(20,480),Size=new Size(700,24),AccessibleName="Status"};f.Controls.Add(st);
 string[] n={"Name","City"};for(int i=0;i<2;i++){f.Controls.Add(new Label{Text=n[i]+":",Location=new Point(20,24+i*36),Size=new Size(60,22)});var t=new TextBox{Name=n[i],AccessibleName=n[i],Location=new Point(90,20+i*36),Size=new Size(260,24)};string k=n[i];t.TextChanged+=(s,e)=>w(k+"="+t.Text);f.Controls.Add(t);}
 var c=new CheckBox{Text="Agree",Location=new Point(90,96)};c.CheckedChanged+=(s,e)=>w("Agree="+c.Checked);f.Controls.Add(c);
 string[] b={"Save","Submit","Refresh","Alpha","Bravo","Charlie","Delta","Echo"};for(int i=0;i<b.Length;i++){string k=b[i];var x=new Button{Text=k,Location=new Point(20+(i%4)*110,140+(i/4)*44),Size=new Size(100,34)};x.Click+=(s,e)=>{st.Text="Status: "+k+" clicked";w("click "+k);};f.Controls.Add(x);}
 var l=new ListBox{Location=new Point(480,20),Size=new Size(280,430)};for(int i=1;i<=60;i++)l.Items.Add("Item "+i);f.Controls.Add(l);
 var tm=new Timer{Interval=life*1000};tm.Tick+=(s,e)=>f.Close();tm.Start();f.Shown+=(s,e)=>w("shown");Application.EnableVisualStyles();Application.Run(f);}}
