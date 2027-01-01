//! Device negotiation is deferred until Apply. The status shows the actual
//! stream, never an unaccepted buffer request.
use super::*;
use ams_engine::{AudioConfig,Deck,ProbeState};

#[derive(Default)]
pub(in crate::app) struct AudioTab {
    pub(super) active: bool,
    pub(in crate::app) check: super::check::Checkup,
    draft: Option<AudioConfig>,
    drivers: Vec<String>,
    device: Option<(String,String)>,
    periods: [Option<(u32,u32,u32,u32,u32)>;2],
}

pub(super) fn driver_name(driver:u8)->String{
    match driver {
        1=>format!("WASAPI · {}",tr("共享模式")),
        2=>format!("WASAPI · {}",tr("独占模式")),
        3=>"ASIO".into(),
        4=>tr("系统兼容").into(),
        _=>tr("自动").into(),
    }
}

fn menu(ui:&mut Ui,area:Rect,id:&str,label:&str,entries:&[String],index:usize,enabled:bool)->Option<usize>{
    let p=ui.painter().clone();
    p.text(area.min,Align2::LEFT_TOP,label,theme::sans(12.5),DIM);
    let slot=Rect::from_min_max(area.min+vec2(0.,23.),area.max);
    let mut child=crate::app::child(ui,slot,id);
    let mut choice=None;
    child.add_enabled_ui(enabled,|ui|{
        ui.spacing_mut().interact_size.y=32.;
        let shown=entries.get(index).map(String::as_str).unwrap_or("—");
        egui::ComboBox::from_id_salt(id).width(slot.width()-6.).truncate()
            .selected_text(RichText::new(shown).font(theme::sans(13.)))
            .show_ui(ui,|ui|{
                for (i,s) in entries.iter().enumerate(){
                    if ui.selectable_label(i==index,s).clicked(){choice=Some(i);}
                }
            }).response.on_hover_text(shown);
    });
    choice
}

pub(super) fn button(ui:&mut Ui,area:Rect,id:&str,title:&str,enable:bool,highlight:bool)->bool{
    let response=widgets::click(ui,area,id,enable);
    let p=ui.painter();
    let fill=if !enable{white(10)}else if highlight{ICE}else if response.hovered(){white(38)}else{white(22)};
    p.rect_filled(area,12.,fill);
    let (text,font)=widgets::fit_title(p,title,13.,11.,area.width()-15.);
    p.text(area.center(),Align2::CENTER_CENTER,text,font,if !enable {alpha(DIM,0.65)}else if highlight {SLOT}else{TEXT});
    response.clicked()&&enable
}

fn requested_frames(cfg:&AudioConfig,ranges:&[Option<(u32,u32,u32,u32,u32)>;2])->Vec<u32>{
    let mut list=vec![0];
    match cfg.driver{
        4=>(),
        0|1 if ranges.iter().any(Option::is_some)=>{
            for &(_,def,step,min,max) in ranges.iter().flatten(){
                if step==0{continue}
                for n in [min,def,32,64,128,256,512,1024,max]{
                    if n>=min && n<=max && n%step==0{list.push(n);}
                }
            }
        }
        _=>list.extend([32,64,128,256,512,1024]),
    }
    list.sort_unstable(); list.dedup();list
}

impl AudioTab {
    pub(in crate::app) fn new(active:bool)->Self{Self{active,..Self::default()}}
    /// Choices that were not applied are dropped; what was measured stays.
    pub(super) fn reset(&mut self){*self=Self{check:std::mem::take(&mut self.check),..Self::default()};}
    /// Show the check of the ways (nothing starts by itself).
    pub(in crate::app) fn open_check(&mut self){self.active=true;self.check.bring_up();}
    pub(in crate::app) fn pose(&mut self,screen:&str,report:std::path::PathBuf){self.check.pose(screen,report);self.active=true;}
    pub(super) fn draw(&mut self,ui:&mut Ui,well:Rect,settings:&mut crate::env::Settings,
                       deck:Option<&Deck>,mic_notice:Option<&str>,busy:bool,did:&mut Did){
        let selected=settings.audio_config();
        if self.draft.is_none(){
            self.drivers=ams_engine::asio_drivers();
            self.draft=Some(selected.clone());
        }
        let device=(settings.output_device.clone(),settings.input_device.clone());
        if self.device.as_ref()!=Some(&device){
            self.periods=[ams_engine::shared_periods(&device.0,false),ams_engine::shared_periods(&device.1,true)];
            self.device=Some(device);
        }
        let state=deck.map_or(ProbeState::Idle,Deck::probe_state);
        let measuring=state==ProbeState::Running;
        let editing=!busy && !measuring && !self.check.running();
        let check=&mut self.check;
        let cfg=self.draft.as_mut().unwrap();
        let area=well.shrink2(vec2(16.,13.));
        let mut child=crate::app::child(ui,area,"device-engine");
        egui::ScrollArea::vertical().id_salt("engine-scroll").auto_shrink([false,false]).show(&mut child,|ui|{
            ui.spacing_mut().item_spacing=vec2(0.,0.);
            let width=area.width()-9.;
            let reserve=|ui:&mut Ui,h:f32|ui.allocate_exact_size(vec2(width,h),Sense::hover()).0;
            let p=ui.painter().clone();
            let para=|ui:&mut Ui,s:&str,col|{
                let g=widgets::wrap(&p,s,theme::sans(12.),col,width-2.);
                let rect=reserve(ui,g.size().y+6.);
                p.galley(rect.min,g,col);
            };
            let row=reserve(ui,62.);
            let split=row.left()+width*0.56;
            let mut ids=vec![0,1,2,4];
            if ams_engine::asio_supported(){ids.insert(3,3);}
            let drivers:Vec<_>=ids.iter().copied().map(driver_name).collect();
            let active=ids.iter().position(|d|*d==cfg.driver).unwrap_or(0);
            let area=Rect::from_min_max(row.min,pos2(split-6.,row.bottom()));
            if let Some(i)=menu(ui,area,"backend",tr("音频驱动"),&drivers,active,editing){
                cfg.driver=ids[i];cfg.frames=0;
                if cfg.driver==3 && !self.drivers.contains(&cfg.asio) {
                    cfg.asio=self.drivers.first().cloned().unwrap_or_default();
                }
            }
            let frames=requested_frames(cfg,&self.periods);
            if !frames.contains(&cfg.frames){cfg.frames=0;}
            let idx=frames.iter().position(|&n|n==cfg.frames).unwrap_or(0);
            let labels:Vec<_>=frames.iter().map(|&n|if n==0{
                if matches!(cfg.driver,3|4){tr("驱动默认").to_string()}else{tr("自动").to_string()}
            }else{format!("{n} {}",tr("帧"))}).collect();
            let area=Rect::from_min_max(pos2(split+6.,row.top()),row.max);
            if let Some(i)=menu(ui,area,"frames",tr("缓冲大小"),&labels,idx,editing&&frames.len()>1){cfg.frames=frames[i];}
            let valid=cfg.driver!=3||self.drivers.contains(&cfg.asio);
            if cfg.driver==3 {
                if self.drivers.is_empty(){para(ui,tr("未检测到 ASIO 驱动。"),WARN);}
                else{
                    let r=reserve(ui,62.);
                    let idx=self.drivers.iter().position(|s|*s==cfg.asio).unwrap_or(usize::MAX);
                    if let Some(i)=menu(ui,r,"asio-device","ASIO",&self.drivers,idx,editing){cfg.asio=self.drivers[i].clone();}
                    para(ui,tr("麦克风使用声卡输入 1，输出使用通道 1 和 2。"),DIM);
                }
            }
            if matches!(cfg.driver,0|1) {
                let item=|v:Option<(u32,u32,u32,u32,u32)>|v.map_or("—".to_string(),|(hz,_,_,lo,hi)|
                    if lo==hi{format!("{:.1} ms",lo as f32*1000./hz as f32)}
                    else{format!("{:.1}–{:.1} ms",lo as f32*1000./hz as f32,hi as f32*1000./hz as f32)});
                para(ui,&format!("{}   ·   {} {}    {} {}",tr("设备周期"),tr("输入"),item(self.periods[1]),tr("输出"),item(self.periods[0])),DIM);
            }
            ui.add_space(5.);
            let apply=reserve(ui,33.);
            if button(ui,apply,"apply-route",tr("应用音频设置"),editing&&valid&&*cfg!=selected,true){
                settings.audio_driver=cfg.driver;
                settings.buffer_frames=cfg.frames;
                settings.asio_device=cfg.asio.clone();
                settings.audio_way=cfg.way;
                did.audio=true;
            }
            ui.add_space(6.);
            para(ui,if busy {tr("任务进行中，暂时无法切换设备。")}else{tr("切换设备将关闭麦克风，并保留编辑和重录。")},if busy{WARN}else{DIM});
            ui.add_space(8.);
            let card=reserve(ui,129.);
            p.rect_filled(card,13.,white(12));
            let x=card.left()+13.;
            p.text(pos2(x,card.top()+17.),Align2::LEFT_CENTER,tr("当前音频路径"),theme::bold(13.),TEXT);
            if let Some(deck)=deck {
                let (mode,out,inp)=deck.audio_status();
                let title=format!("{} · {:.1} kHz",driver_name(mode),deck.sample_rate() as f32/1000.);
                let (text,font)=widgets::fit_title(&p,&title,12.5,10.5,card.width()*0.55);
                p.text(pos2(card.right()-13.,card.top()+17.),Align2::RIGHT_CENTER,text,font,ICE);
                let parts=deck.monitor_latency_parts();
                let tags=[tr("输入"),tr("耳返缓冲"),tr("实时修音"),tr("输出")];
                let available=width-12.;
                let mut widths=[available/4.;4];
                let measured=tags.map(|s|widgets::text_width(&p,s,theme::bold(12.))+10.);
                let extra=|i:usize|(measured[i]-available/4.).max(0.);
                let total=extra(1)+extra(2);
                if total>0. {
                    let budget=total.min((available/2.-152.).max(0.));
                    widths[0]-=budget/2.;
                    widths[3]-=budget/2.;
                    for i in [1,2]{widths[i]+=budget*extra(i)/total;}
                }
                let mut col=card.left()+6.;
                for (i,tag) in tags.iter().enumerate(){
                    let w=widths[i];
                    let x=col+w/2.;
                    col+=w;
                    let (t,f)=widgets::fit_title(&p,tag,12.,10.,w-6.);
                    p.text(pos2(x,card.top()+46.),Align2::CENTER_CENTER,t,f,DIM);
                    let value=parts.map_or("—".into(),|v|format!("{:.1} ms",1000.*v[i]));
                    p.text(pos2(x,card.top()+69.),Align2::CENTER_CENTER,value,theme::bold(14.),TEXT);
                }
                p.line_segment([pos2(x,card.bottom()-40.),pos2(card.right()-13.,card.bottom()-40.)],Stroke::new(1.0_f32,white(20)));
                let f=|v:u32|if v==0{"—".to_string()}else{v.to_string()};
                let detail=format!("{} {}   ·   {} {}  {}",tr("输入"),f(inp),tr("输出"),f(out),tr("帧"));
                let (t,font)=widgets::fit_title(&p,&detail,12.,10.,width*0.62);
                p.text(pos2(x,card.bottom()-20.),Align2::LEFT_CENTER,t,font,DIM);
                let total=parts.map_or("—".into(),|v|format!("≈ {:.1} ms",v.iter().sum::<f64>()*1000.));
                p.text(pos2(card.right()-13.,card.bottom()-20.),Align2::RIGHT_CENTER,total,theme::bold(16.),ICE);
                if let Some(reason)=deck.audio_fallback(){
                    ui.add_space(5.);
                    para(ui,tr("当前驱动不可用，已回退至系统兼容模式。"),WARN);
                    ui.interact(card,ui.id().with("driver-error"),Sense::hover()).on_hover_text(reason);
                }
                ui.add_space(6.);
                para(ui,tr("以上为设备报告的数值，不含系统降噪和耳机音效的延迟。"),DIM);
            }else{
                widgets::fit_paragraph(&p,card.shrink2(vec2(14.,42.)),tr("打开歌曲后显示实际缓冲和延迟。"),13.,11.,DIM);
            }
            if let Some(said)=mic_notice {
                ui.add_space(6.);
                para(ui,said,WARN);
            }
            ui.add_space(12.);
            // The microphone past the noise reduction: applied at once.
            let title=widgets::wrap(&p,tr("使用原始麦克风信号"),theme::bold(13.),TEXT,width-64.);
            let refused=settings.audio_way>0 && deck.is_some_and(|d|d.input_device().is_some()&&d.audio_way()==0);
            let (text,ink)=if refused {(tr("设备不支持，正在使用标准方式。"),WARN)}
                else if selected.driver>1 {(tr("仅适用于自动和共享模式。"),DIM)}
                else {(tr("绕过系统降噪，可能减少延迟和拖尾。录音会保留更多环境声。"),DIM)};
            let caption=widgets::wrap(&p,text,theme::sans(12.),ink,width-64.);
            let row=reserve(ui,title.size().y+caption.size().y+5.);
            let below=row.top()+title.size().y+3.;
            p.galley(row.min,title,TEXT);
            p.galley(pos2(row.left(),below),caption,ink);
            let on=settings.audio_way>0 && selected.driver<2;
            if widgets::toggle(ui,"raw-microphone",pos2(row.right()-23.,row.center().y),on,editing&&selected.driver<2,"").clicked(){
                settings.audio_way=u8::from(!on);
                cfg.way=settings.audio_way;
                did.audio=true;
            }
            ui.add_space(16.);
            // ASIO has one way only: there the simple test of the round trip.
            if cfg!(windows) && deck.is_none_or(|d|d.audio_status().0!=3) {
                check.draw(ui,width,settings,cfg,deck,busy,did);
                return;
            }
            let row=reserve(ui,33.);
            p.text(row.left_center(),Align2::LEFT_CENTER,tr("延迟测试"),theme::bold(15.),TEXT);
            let action=Rect::from_min_max(pos2(row.center().x,row.top()),row.max);
            let ready=editing && deck.is_some_and(Deck::can_probe);
            if button(ui,action,"measure",if measuring{tr("停止测量")}else{tr("开始测量")},ready||measuring,false){
                if let Some(d)=deck{if measuring{d.cancel_probe()}else{d.start_probe();}}
                ui.ctx().request_repaint();
            }
            ui.add_space(7.);
            match state{
                ProbeState::Measured(ms)=>{
                    para(ui,&format!("{}   {:.1} ms",tr("声学往返"),ms),ICE);
                    para(ui,tr("仅测量设备与声学路径，不含修音处理。"),DIM);
                }
                ProbeState::Failed=>para(ui,tr("无法识别测试信号，请检查设备和音量。"),WARN),
                ProbeState::Running=>{para(ui,tr("等待回声"),ICE);ui.ctx().request_repaint_after(std::time::Duration::from_millis(80));}
                _=>if !ready{para(ui,tr("暂停播放，关闭耳返并打开麦克风后可测量。"),DIM);},
            }
            if !measuring{para(ui,tr("将耳机靠近麦克风并调低音量。开始后将播放两声短音，不保存录音。"),DIM);}
        });
    }
}
#[cfg(test)]
mod tests{
    use super::*;
    #[test]
    fn periods_offer_only_supported_shared_sizes() {
        let cfg=AudioConfig::default();
        assert_eq!(requested_frames(&cfg,&[Some((48000,480,480,480,480));2]),[0,480]);
        let modes=requested_frames(&cfg,&[Some((48000,480,16,96,480)),None]);
        assert_eq!(modes,[0,96,128,256,480]);
    }
}
