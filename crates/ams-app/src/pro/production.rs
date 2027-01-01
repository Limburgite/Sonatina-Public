//! Timeline and saved versions in the professional console.
use super::{card, child, App, Act, Pill, widgets, tr, theme, DIM, ICE, TEXT, PEACH};
use crate::song::{Song,arrangement::{self,MAX_LAYERS,MAX_POINTS,Insert,Arrangement}};
use eframe::egui::{self, Ui, Rect, vec2, pos2, Align2, Stroke, Sense};
use ams_core::Result;

fn chip(ui:&mut Ui,label:&str,on:bool,enabled:bool)->bool {
    let width=widgets::pill_width(ui.painter(),label,false,29.);
    let (r,_)=ui.allocate_exact_size(vec2(width,30.),Sense::hover());
    let id=ui.next_auto_id();
    widgets::pill(ui,id,pos2(r.left(),r.center().y),29.,None,label,if on{Pill::On}else{Pill::Frost},enabled).0.clicked()
}
fn num<N:egui::emath::Numeric>(ui:&mut Ui,caption:&str,value:&mut N,min:N,max:N,step:f64,suffix:&str)->bool {
    if !caption.is_empty(){ui.colored_label(DIM,caption);}
    ui.add(egui::DragValue::new(value).speed(step).range(min..=max).suffix(suffix).max_decimals(3)).changed()
}
fn commit(song:&mut Song,before:Arrangement,acts:&mut Vec<Act>)->Result<()> {
    if song.work.arrangement==before{return Ok(());}
    if let Err(e)=song.save_arrangement(){song.work.arrangement=before;return Err(e);}
    song.work.undo.push(before);
    if song.work.undo.len()>48{song.work.undo.remove(0);}
    song.work.redo.clear();
    song.set_comparing(false);
    acts.push(Act::Studio);
    Ok(())
}

impl App {
    pub(super) fn production(&mut self,ui:&mut Ui,area:Rect,acts:&mut Vec<Act>)->Result<bool> {
        let Some(song)=self.song.as_mut() else{return Ok(false)};
        let top=area.top()+47.;
        let mut bar=child(ui,Rect::from_min_size(pos2(area.left(),top),vec2(area.width(),40.)),"studio-nav");
        let duration=song.mix.as_ref().map_or_else(||song.deck.duration_secs(),|m|m.0.duration_secs()).max(0.5);
        let mut changed=false;
        bar.horizontal(|ui|{
            ui.spacing_mut().item_spacing.x=6.;
            for (i,key) in [tr("控制台"),tr("多轨编排"),tr("修音版本")].into_iter().enumerate(){
                if chip(ui,key,song.work.tab==i,true){song.work.tab=i;song.work.confirm=None;song.work.confirm_load=None;}
            }
            ui.add_space(12.);
            let w=&mut song.work;
            if chip(ui,tr("片段循环"),w.looping,duration>=0.5) {w.looping=!w.looping;changed=true;}
            w.from=w.from.min(duration-0.5).max(0.);
            w.to=w.to.clamp(w.from+0.5,duration);
            changed |= num(ui,"",&mut w.from,0.,w.to-0.5,0.01," s");
            ui.colored_label(DIM,"–");
            changed |= num(ui,"",&mut w.to,w.from+0.5,duration,0.01," s");
            if let Some(deck)=&song.preview {
                if ui.available_width()>85.{ui.colored_label(ICE,format!("{:.2} s",deck.position_secs()));}
            }
        });
        if changed{song.update_loop()?;}
        if let Some(rx)=&song.work.pending {
            match rx.try_recv(){
                Ok(result)=>{
                    song.work.pending=None;
                    let old=song.work.arrangement.clone();
                    song.append_audio(result?)?;
                    commit(song,old,acts)?;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected)=>{song.work.pending=None;return Err(ams_core::Error::Invalid(tr("音频导入中断，请再试一次。").into()));}
                _=>{}
            }
        }
        let rect=Rect::from_min_max(pos2(area.left(),top+42.),area.max);
        match song.work.tab {
            1=>{arrange(ui,rect,song,&mut self.settings,acts)?;Ok(true)}
            2=>{
                let inner=card(ui.painter(),rect,tr("修音版本"));
                let mut pane=child(ui,Rect::from_min_max(inner.min+vec2(0.,34.),inner.max),"snapshots");
                let mut save=false;
                pane.horizontal(|ui|{
                    ui.add(egui::TextEdit::singleline(&mut song.work.title).desired_width(200.).char_limit(48).hint_text(tr("版本名称")));
                    save=chip(ui,tr("保存版本"),true,song.take.is_some() && song.work.versions.len()<24);
                    ui.colored_label(DIM,format!("{}/24",song.work.versions.len()));
                });
                pane.add_space(5.);
                pane.colored_label(DIM,tr("包含逐音编辑、效果、编排和母带。限当前录音载入。"));
                if save {song.snapshot(&self.settings)?;}
                pane.add_space(12.);
                let mut action=None;
                egui::ScrollArea::vertical().show(&mut pane,|ui|{
                    for (i,v) in song.work.versions.iter().enumerate().rev(){
                        ui.push_id(i,|ui|{
                            let ok=song.take.as_ref().is_some_and(|t|t.asset.id==v.take);
                            let r=super::block(ui,ui.available_width()-12.,64.);
                            let p=ui.painter();
                            let ink=hue(i);
                            p.rect_filled(r,10.,Color32::from_black_alpha(48));
                            p.rect_filled(Rect::from_min_size(r.min+vec2(2.,6.),vec2(3.,52.)),1.5,ink);
                            p.text(r.left_center()+vec2(18.,0.),Align2::LEFT_CENTER,format!("{:02}",i+1),theme::bold(16.),ink);
                            let name=widgets::elide(p,&v.name,theme::bold(16.),r.width()-420.);
                            p.text(r.min+vec2(55.,9.),Align2::LEFT_TOP,name,theme::bold(16.),TEXT);
                            let mode=super::TUNE_PRESETS.iter().find(|x|x.0==v.mode).map_or(tr("自定义"),|x|tr(x.1));
                            p.text(r.min+vec2(55.,35.),Align2::LEFT_TOP,format!("{}   ·   {} CH   ·   {:.0} LUFS",mode,2+v.arrangement.layers.len(),v.studio.target_lufs),theme::sans(12.5),DIM);
                            let del=if song.work.confirm==Some(i){tr("确认删除")}else{tr("删除")};
                            let rx=r.right()-14.-widgets::pill_width(p,del,false,30.);
                            if widgets::pill(ui,("del-snap",i),pos2(rx,r.center().y),30.,None,del,Pill::Ghost,true).0.clicked(){action=Some((i,true));}
                            let key=if song.work.confirm_load==Some(i){tr("确认载入")}else{tr("载入")};
                            let xx=rx-12.-widgets::pill_width(p,key,false,30.);
                            if widgets::pill(ui,("load-snap",i),pos2(xx,r.center().y),30.,None,key,Pill::Frost,ok).0.clicked(){action=Some((i,false));}
                            ui.add_space(6.);
                        });
                    }
                });
                if let Some((i,remove))=action{
                    if remove {
                        if song.work.confirm==Some(i) {
                            let old=song.work.versions.remove(i);
                            if let Err(e)=song.save_arrangement(){song.work.versions.insert(i,old);return Err(e);}
                            song.work.confirm=None;
                        }else{song.work.confirm=Some(i);song.work.confirm_load=None;}
                    }else if song.work.confirm_load!=Some(i) {
                        // It replaces the tracks, the voices, the note edits
                        // and the mix, and cannot be taken back: asked twice.
                        song.work.confirm_load=Some(i);
                        song.work.confirm=None;
                    }else{
                        song.restore_version(&mut self.settings,i)?;
                        self.note_view=Default::default();
                        song.work.confirm=None;
                        song.work.confirm_load=None;
                        acts.push(Act::Studio);
                        self.info(tr("已载入修音版本"));
                    }
                }
                Ok(true)
            }
            _=>Ok(false)
        }
    }
}

use egui::{Color32,Pos2,StrokeKind};
use crate::song::arrangement::Work;
fn hue(i:usize)->Color32 {
    [PEACH,ICE,Color32::from_rgb(157,233,200),Color32::from_rgb(210,186,255),Color32::from_rgb(249,217,153)][i%5]
}
fn line(ui:&Ui,a:Pos2,b:Pos2,c:Color32){ui.painter().line_segment([a,b],Stroke::new(1.0_f32,c));}
fn small(ui:&Ui,id:impl std::hash::Hash,r:Rect,name:&str,on:bool,c:Color32,tip:&str)->bool{
    let res=widgets::click(ui,r,id,true).on_hover_text(tip);
    let p=ui.painter();
    p.rect_filled(r,5.,if on{c}else{theme::white(if res.hovered(){42}else{17})});
    p.text(r.center(),Align2::CENTER_CENTER,name,theme::bold(12.),if on{Color32::from_rgb(10,24,48)}else{TEXT});
    res.clicked()
}
fn wave(ui:&Ui,r:Rect,peaks:&ams_dsp::Peaks,offset:f64,seconds:f64,c:Color32){
    let ch=peaks.channels as usize;
    if ch==0 || peaks.block==0 || r.width()<1. || seconds<=0.{return;}
    let blocks=peaks.blocks();
    let scale=peaks.sample_rate as f64/peaks.block as f64;
    let count=(r.width()*ui.ctx().pixels_per_point().min(1.5)).ceil() as usize;
    let index=|i:usize|((offset+i as f64/count as f64*seconds)*scale) as usize;
    let tracks=ch.min(2);
    let thick=r.height()/tracks as f32;
    let p=ui.painter().with_clip_rect(r.intersect(ui.clip_rect()));
    // Batch the peak envelope. Avoid a separate stroked path and
    // tessellation allocation for every physical pixel of every track.
    if !ui.is_rect_visible(r) || blocks == 0 { return; }
    let mut mesh = egui::Mesh::default();
    mesh.vertices.reserve(4*count*tracks);
    mesh.indices.reserve(6*count*tracks);
    let half = 0.5 * r.width() / count as f32;
    for channel in 0..tracks{
        let y=r.top()+thick*(channel as f32+0.5);
        for i in 0..count {
            let from=index(i);
            let end=index(i+1).max(from+1).min(blocks);
            if from>=end{continue;}
            let mut hi=0f32;let mut lo=0f32;
            for k in from..end {
                let j=2*(k*ch+channel);
                lo=lo.min(peaks.data[j]);hi=hi.max(peaks.data[j+1]);
            }
            let x=r.left()+(i as f32+0.5)/count as f32*r.width();
            let peak=|amp:f32|amp.clamp(0.,1.).sqrt()*thick*0.46;
            mesh.add_colored_rect(Rect::from_min_max(pos2(x-half,y-peak(hi)-0.5),
                pos2(x+half,y+peak(-lo)+0.5)),c);
        }
    }
    if !mesh.is_empty() { p.add(egui::Shape::mesh(mesh)); }
}

fn section(ui:&mut Ui,title:&str,detail:&str,ink:Color32){
    let r=super::block(ui,ui.available_width()-5.,24.);
    let p=ui.painter();
    p.rect_filled(Rect::from_min_size(r.left_center()-vec2(0.,6.),vec2(3.,12.)),1.5,ink);
    let detail_width=widgets::text_width(p,detail,theme::sans(11.5))+16.;
    let badge=Rect::from_center_size(r.right_center()-vec2(detail_width*0.5,0.),vec2(detail_width,20.));
    p.rect_filled(badge,6.,theme::alpha(ink,0.10));
    p.text(badge.center(),Align2::CENTER_CENTER,detail,theme::sans(11.5),ink);
    let (shown,font)=widgets::fit_title(p,title,14.,11.5,badge.left()-r.left()-20.);
    let bounds=p.text(r.left_center()+vec2(10.,0.),Align2::LEFT_CENTER,&shown,font,TEXT);
    if title!=shown {
        ui.interact(bounds,ui.id().with(("full-heading",r.top().to_bits())),Sense::hover()).on_hover_text(title);
    }
}
fn fader(ui:&mut Ui,label:&str,x:&mut f32,min:f32,max:f32,reset:f32,step:f32,unit:&str,ink:Color32)->bool{
    let r=super::block(ui,ui.available_width()-6.,43.);
    let text=match unit {"dB"=>format!("{:+.1} dB",*x),"LR" if x.abs()<0.005=>"C".into(),
        "LR"=>format!("{} {:.0}",if *x<0.{"L"}else{"R"},x.abs()*100.),"Q"=>format!("{:.2}",*x),
        "F"=>format!("{:.0} %",*x*100.),_=>format!("{:.0} {}",*x,unit)};
    let p=ui.painter().clone();
    let available=r.width()-widgets::text_width(&p,&text,theme::bold(13.))-12.;
    let mut font_size=13.;
    while font_size>11. && widgets::text_width(&p,label,theme::sans(font_size))>available {font_size-=0.5;}
    let name=widgets::elide(&p,label,theme::sans(font_size),available);
    let bounds=p.text(r.min,Align2::LEFT_TOP,&name,theme::sans(font_size),DIM);
    if name!=label {
        ui.interact(bounds,ui.id().with(("full-fader",r.top().to_bits())),Sense::hover()).on_hover_text(label);
    }
    p.text(r.right_top(),Align2::RIGHT_TOP,text,theme::bold(13.),TEXT);
    let x0=r.left()+5.;let x1=r.right()-5.;let y=r.bottom()-13.;
    let rail=Rect::from_min_max(pos2(x0,y-1.6),pos2(x1,y+1.6));
    let resp=ui.interact(rail.expand2(vec2(5.,10.)),ui.next_auto_id(),Sense::click_and_drag()).on_hover_cursor(egui::CursorIcon::ResizeHorizontal);
    let old=*x;
    if resp.double_clicked(){*x=reset;}
    else if let Some(at)=resp.interact_pointer_pos().filter(|_|resp.clicked()||resp.dragged()){
        *x=(((min+(at.x-x0)/(x1-x0)*(max-min))/step).round()*step).clamp(min,max);
    }
    let position=|v:f32|x0+((v-min)/(max-min)).clamp(0.,1.)*(x1-x0);
    let start=position(reset);let at=position(*x);
    p.rect_filled(rail,2.,theme::white(32));
    for tick in 0..=10{
        let x=x0+(x1-x0)*tick as f32/10.;
        line(ui,pos2(x,y+5.),pos2(x,y+if tick%5==0{10.}else{7.}),theme::white(55));
    }
    p.rect_filled(Rect::from_min_max(pos2(at.min(start),rail.top()),pos2(at.max(start),rail.bottom())),2.,ink);
    line(ui,pos2(start,y-4.),pos2(start,y+5.),TEXT);
    p.circle_filled(pos2(at,y),if resp.dragged(){7.}else{5.5},TEXT);
    p.circle_filled(pos2(at,y),2.5,ink);
    old!=*x
}
fn ruler(ui:&mut Ui,w:&mut Work,extent:f64,secret:f32)->(f32,f32,f64,f64){
    let r=super::block(ui,ui.available_width()-10.,29.);
    let x0=r.left()+secret;let x1=r.right();
    if small(ui,"zoom-out",Rect::from_min_size(r.min+vec2(1.,3.),vec2(24.,22.)),"−",false,ICE,"−"){w.zoom=(w.zoom-1.).max(0.);}
    if small(ui,"zoom-in",Rect::from_min_size(r.min+vec2(30.,3.),vec2(24.,22.)),"+",false,ICE,"+"){w.zoom=(w.zoom+1.).min(7.);}
    let zoom=2f64.powf(w.zoom);
    let span=(extent/zoom).max(0.5);
    w.left=w.left.clamp(0.,(extent-span).max(0.));
    if w.cursor<w.left || w.cursor>w.left+span {w.left=(w.cursor-span/2.).clamp(0.,(extent-span).max(0.));}
    if small(ui,"zoom-reset",Rect::from_min_size(r.min+vec2(60.,3.),vec2(57.,22.)),&format!("× {zoom:.0}"),false,ICE,"× 1"){w.zoom=0.;}
    let first=w.left;
    let axis=Rect::from_min_max(pos2(x0,r.top()),r.max);
    if let Some(at)=ui.interact(axis,ui.id().with("ruler"),Sense::click_and_drag()).on_hover_text(tr("定位")).interact_pointer_pos(){
        w.cursor=first+((at.x-x0)/(x1-x0)).clamp(0.,1.) as f64*span;
    }
    for i in 0..=20 {
        let x=x0+(x1-x0)*i as f32/20.;
        let t=first+i as f64*span/20.;
        if i%5==0 {
            ui.painter().text(pos2(x,r.top()),if i==20{Align2::RIGHT_TOP}else if i==0{Align2::LEFT_TOP}else{Align2::CENTER_TOP},format!("{:02}:{:05.2}",(t/60.) as u32,t%60.),theme::sans(11.5),DIM);
        }
        line(ui,pos2(x,r.bottom()-if i%5==0{9.}else{4.}),pos2(x,r.bottom()),theme::white(75));
    }
    (x0,x1,first,span)
}
fn arrange(ui:&mut Ui,rect:Rect,song:&mut Song,settings:&mut crate::env::Settings,acts:&mut Vec<Act>)->Result<()> {
    let mut before=song.work.arrangement.clone();
    // Give text fields and active drags priority over arrangement shortcuts.
    let mut history=if ui.ctx().wants_keyboard_input() || ui.ctx().is_using_pointer() {
        None
    } else {
        ui.input_mut(|input| {
            use egui::{Key,Modifiers};
            if input.consume_key(Modifiers::COMMAND|Modifiers::SHIFT,Key::Z)
                || input.consume_key(Modifiers::COMMAND,Key::Y) {Some(true)}
            else if input.consume_key(Modifiers::COMMAND,Key::Z) {Some(false)}
            else {None}
        })
    };
    let mut file=false;
    let mut empty=false;
    let mut error=None;
    let base=song.deck.duration_secs();
    let deck_play=song.preview.as_ref().map(|d|d.position_secs());
    let split=rect.right()-(rect.width()*0.305).clamp(286.,390.);
    let panel=Rect::from_min_max(rect.min,pos2(split-11.,rect.bottom()));
    let detail=Rect::from_min_max(pos2(split,rect.top()),rect.max);
    theme::glass(ui.painter(),panel,21.);
    theme::glass(ui.painter(),detail,21.);
    let mut pane=child(ui,panel.shrink2(vec2(15.,12.)),"daw-lanes");
    pane.set_clip_rect(pane.clip_rect().intersect(panel.shrink(5.)));
    let w=&mut song.work;
    let count=w.arrangement.layers.len()+2;
    w.row=w.row.min(count-1);
    // Keep the scale fixed while the user moves or trims the last clip.
    let extent=w.gesture.as_ref().unwrap_or(&w.arrangement).layers.iter().map(|l|l.start+l.length).fold(base.max(0.5),f64::max);
    w.cursor=w.cursor.min(extent);
    let mut ids=vec![song.take.as_ref().map(|t|t.asset.id.clone()).unwrap_or_default(),song.parts.accompaniment.id.clone()];
    ids.extend(w.arrangement.layers.iter().map(|l|l.asset.clone()));
    w.waves.retain(|key,_|ids.contains(key));
    for k in &ids {
        if !w.waves.contains_key(k){
            if let Some(asset)=song.dir.project.asset(k){
                w.waves.insert(k.clone(),song.dir.peaks(asset).ok());
            }
        }
    }
    pane.spacing_mut().item_spacing=vec2(5.,4.);
    pane.horizontal_wrapped(|ui|{
        file=chip(ui,if w.pending.is_some(){tr("正在导入…")}else{tr("导入音轨")},true,w.pending.is_none() && count<MAX_LAYERS+2);
        if chip(ui,tr("撤销"),false,!w.undo.is_empty()){history=Some(false);}
        if chip(ui,tr("重做"),false,!w.redo.is_empty()){history=Some(true);}
        empty=chip(ui,tr("从此试听"),false,true);
        if song.solo_vocal.is_some() || w.extra_solo.is_some(){
            if chip(ui,tr("混音"),false,true){song.solo_vocal=None;w.extra_solo=None;acts.push(Act::Studio);}
        }
        num(ui,"",&mut w.cursor,0.,extent,0.01," s");
    });
    let required=widgets::text_width(pane.painter(),tr("伴奏"),theme::bold(13.5)).max(widgets::text_width(pane.painter(),tr("人声"),theme::bold(13.5)));
    let head=(required+51.).clamp(151.,215.);
    let (x0,x1,first,span)=ruler(&mut pane,w,extent,head);
    let x=|t:f64|x0+(x1-x0)*((t-first)/span) as f32;
    let time=|px:f32|first+((px-x0)/(x1-x0)).clamp(0.,1.) as f64*span;
    let h=(pane.available_height()-136.).max(105.);
    let mut cursor=w.cursor;
    let mut play_now=false;
    egui::ScrollArea::vertical().id_salt("lanes").auto_shrink([false,false]).max_height(h).show(&mut pane,|ui|{
        ui.spacing_mut().item_spacing.y=4.;
        let lane_h=((h-4.*(count.min(4)-1) as f32)/(count.min(4) as f32)).clamp(65.,126.);
        for i in 0..count {
            let selected=i==w.row;
            let (name,start,len,offset,gain,pan)=match i {
                0=>(tr("人声"),song.take.as_ref().map_or(0.,|t|t.song_start_secs.max(0.)),song.take.as_ref().map_or(base,|t|t.pitch.midi.len() as f64*t.pitch.hop_secs),song.take.as_ref().map_or(0.,|t|(-t.song_start_secs).max(0.)),settings.vocal_trim_db,settings.studio.vocal_pan),
                1=>(tr("伴奏"),0.,base,0.,settings.studio.backing_db,settings.studio.backing_pan),
                _=>{let l=&w.arrangement.layers[i-2];(l.name.as_str(),l.start,l.length,l.offset,l.db,l.pan)}
            };
            let r=super::block(ui,x1-x0+head,lane_h);
            if !ui.is_rect_visible(r){continue;}
            let strip=match i{0=>&w.arrangement.voice,1=>&w.arrangement.music,_=>&w.arrangement.layers[i-2].strip};
            let solo=if i<2{song.solo_vocal==Some(i==0)}else{w.extra_solo==Some(i-2)};
            let muted=strip.muted;
            let dim=muted || (!solo && (w.extra_solo.is_some()||song.solo_vocal.is_some()));
            let ink=hue(i);
            let paint=ui.painter();
            paint.rect_filled(r,8.,Color32::from_black_alpha(53));
            let heading=Rect::from_min_max(r.min,pos2(x0-4.,r.bottom()));
            paint.rect_filled(heading,7.,if selected{theme::alpha(ink,0.16)}else{theme::white(12)});
            paint.rect_filled(Rect::from_min_size(r.left_top()+vec2(1.,4.),vec2(3.,r.height()-8.)),2.,ink);
            let caption=Rect::from_min_size(r.min+vec2(8.,3.),vec2(head-15.,24.));
            if widgets::click(ui,caption,("choose",i),true).on_hover_text(name).clicked(){w.row=i;}
            paint.text(caption.left_center(),Align2::LEFT_CENTER,format!("{:02}",i+1),theme::bold(11.5),ink);
            paint.text(caption.left_center()+vec2(22.,0.),Align2::LEFT_CENTER,widgets::elide(paint,name,theme::bold(13.5),head-44.),theme::bold(13.5),TEXT);
            let y=r.top()+36.;
            let m=small(ui,("mute",i),Rect::from_min_size(pos2(r.left()+9.,y-9.),vec2(25.,19.)),"M",muted,PEACH,tr("静音"));
            let s=small(ui,("solo",i),Rect::from_min_size(pos2(r.left()+38.,y-9.),vec2(25.,19.)),"S",solo,theme::WARN,tr("独听此轨"));
            paint.text(pos2(x0-13.,y),Align2::RIGHT_CENTER,format!("{gain:+.1} dB"),theme::sans(12.),if dim{DIM}else{TEXT});
            if r.height()>80.{
                let desc=if i<2 {format!("{len:.2} s")}else{format!("{start:.2} – {:.2} s",start+len)};
                paint.text(pos2(r.left()+10.,r.top()+57.),Align2::LEFT_CENTER,desc,theme::sans(11.5),DIM);
                if !strip.inserts.is_empty(){paint.text(pos2(x0-13.,r.top()+57.),Align2::RIGHT_CENTER,"FX",theme::bold(11.),if strip.bypass{DIM}else{ink});}
            }
            let bar=Rect::from_min_size(pos2(r.left()+10.,r.bottom()-12.),vec2(head-26.,3.));
            paint.rect_filled(bar,1.,theme::white(24));
            let knob=pos2(bar.center().x+pan*bar.width()/2.,bar.center().y);
            paint.rect_filled(Rect::from_two_pos(bar.center_top(),knob+vec2(0.,1.5)),1.,ink);
            paint.circle_filled(knob,3.,ink);
            let grid=Rect::from_min_max(pos2(x0,r.top()),r.max);
            let lane=paint.with_clip_rect(grid.intersect(ui.clip_rect()));
            for tick in 0..=20{
                let x=x0+(x1-x0)*tick as f32/20.;
                lane.vline(x,r.y_range(),Stroke::new(1.0_f32,theme::white(if tick%5==0{36}else{10})));
            }
            let visible_a=start.max(first);
            let visible_b=(start+len).min(first+span);
            if visible_b>visible_a{
                let region=Rect::from_min_max(pos2(x(visible_a),r.top()+3.),pos2(x(visible_b),r.bottom()-3.));
                lane.rect_filled(region,5.,theme::alpha(ink,if dim{0.04}else if selected{0.18}else{0.11}));
                lane.rect_stroke(region,5.,Stroke::new(1.0_f32,theme::alpha(ink,if selected{0.85}else{0.32})),StrokeKind::Inside);
                let top=Rect::from_min_size(region.min,vec2(region.width(),15.));
                lane.rect_filled(top,3.,theme::alpha(ink,0.12));
                if region.width()>52.{
                    lane.text(top.left_center()+vec2(12.,0.),Align2::LEFT_CENTER,widgets::elide(&lane,&format!("{name}    ·    {len:.2} s"),theme::sans(10.5),region.width()-25.),theme::sans(10.5),ink);
                }
                if let Some(Some(peaks))=w.waves.get(&ids[i]){
                    let body=Rect::from_min_max(pos2(region.left(),top.bottom()+1.),region.max-vec2(0.,2.));
                    wave(ui,body,peaks,offset+visible_a-start,visible_b-visible_a,theme::alpha(ink,if dim{0.23}else{0.89}));
                }
                if i>=2 {
                    let index=i-2;
                    let layer=&w.arrangement.layers[index];
                    let (fade_in,fade_out)=layer.fades();
                    // Draw in timeline coordinates, even if part of the clip is off screen.
                    for (left,fade,power) in [(true,fade_in,layer.power_in),(false,fade_out,layer.power_out)] {
                        if fade<=0. {continue;}
                        let at=|n:usize| {
                            let t=n as f64/24.;
                            let gain=if power {(t*std::f64::consts::FRAC_PI_2).sin()} else {t};
                            let time=if left {start+fade*t} else {start+len-fade*t};
                            pos2(x(time),region.bottom()-3.-(region.height()-21.)*gain as f32)
                        };
                        for n in 0..24 {lane.line_segment([at(n),at(n+1)],Stroke::new(1.4_f32,ink));}
                    }
                    // Separate hit regions so a seek cannot also move or trim the clip.
                    let handle=(region.width()/4.).min(10.);
                    let mut title=top;
                    if visible_a==start {title.min.x+=handle;}
                    if visible_b==start+len {title.max.x-=handle;}
                    let left=Rect::from_min_max(top.min,title.left_bottom());
                    let right=Rect::from_min_max(title.right_top(),top.max);
                    for (mode,rect) in [(0,title),(1,left),(2,right)] {
                        if rect.width()<1. {continue;}
                        let response=ui.interact(rect,ui.id().with(("edit-clip",i,mode)),Sense::click_and_drag())
                            .on_hover_cursor(if mode==0 {egui::CursorIcon::Grab} else {egui::CursorIcon::ResizeHorizontal})
                            .on_hover_text(if mode==0 {tr("拖动标题移动片段，Alt 滑动素材，Shift 暂停吸附。")} else {tr("拖动边缘裁剪，Shift 暂停吸附。")});
                        if mode!=0 {
                            lane.rect_filled(rect.shrink(1.),2.,theme::alpha(ink,if response.hovered(){0.95}else{0.45}));
                            if rect.width()>5. {lane.vline(rect.center().x,rect.shrink(4.).y_range(),Stroke::new(1.4_f32,TEXT));}
                        }
                        if response.clicked() || response.dragged() {w.row=i;w.selection=None;}
                        if response.dragged() {
                            let origin=ui.input(|s|s.pointer.press_origin());
                            let Some((origin,at))=origin.zip(response.interact_pointer_pos()) else {continue};
                            let old=w.gesture.get_or_insert_with(||before.clone());
                            if index>=old.layers.len(){continue;}
                            let mut next=old.layers[index].clone();
                            let seconds=span/(x1-x0).max(1.) as f64;
                            let delta=(at.x-origin.x) as f64*seconds;
                            let keys=ui.input(|s|s.modifiers);
                            let threshold=if keys.shift {0.} else {(7.*seconds).min(0.25)};
                            let snap=|t|old.snap(index,t,cursor,threshold);
                            if mode==1 {next.trim(true,snap(next.start+delta));}
                            else if mode==2 {next.trim(false,snap(next.end()+delta));}
                            else if keys.alt {
                                next.offset=(next.offset-delta).clamp(0.,(next.duration-next.length).max(0.));
                            } else {
                                let a=next.start+delta;
                                let b=next.end()+delta;
                                let near=snap(a);
                                let far=snap(b);
                                let at=if near==a && far!=b {far-next.length} else {near};
                                next.start=at.clamp(0.,(1800.-next.length).max(0.));
                            }
                            if !keys.alt || mode!=0 {
                                let t=if mode==2 {next.end()} else {next.start};
                                lane.vline(x(t),r.y_range(),Stroke::new(2.0_f32,TEXT));
                            }
                            w.arrangement.layers[index]=next;
                        }
                    }
                }
            }
            let area=Rect::from_min_max(grid.min+vec2(0.,if i>=2{19.}else{0.}),grid.max);
            let origin=if i>=2 {start-offset} else {0.};
            for edit in &w.arrangement.strip(i).ranges {
                let left=(origin+edit.start).max(visible_a);
                let right=(origin+edit.end).min(visible_b);
                if right<=left {continue;}
                let band=Rect::from_min_max(pos2(x(left),r.top()+19.),pos2(x(right),r.bottom()-3.));
                let gap=edit.gain.is_none();
                lane.rect_filled(band,2.,if gap {Color32::from_rgba_unmultiplied(10,18,35,226)} else {theme::alpha(ink,0.2)});
                lane.hline(band.x_range(),band.bottom()-1.,Stroke::new(2.0_f32,if gap {PEACH}else{ink}));
                let label=edit.gain.map_or("−∞".to_owned(),|v|format!("{v:+.1} dB"));
                if band.width()>widgets::text_width(&lane,&label,theme::bold(11.5))+8. {
                    let tag=Rect::from_center_size(band.center(),vec2(band.width().min(76.),18.));
                    lane.rect_filled(tag,5.,Color32::from_black_alpha(180));
                    lane.text(band.center(),Align2::CENTER_CENTER,label,theme::bold(11.5),if gap{PEACH}else{TEXT});
                }
            }
            let response=ui.interact(area,ui.id().with(("seek",i)),Sense::click_and_drag())
                .on_hover_cursor(egui::CursorIcon::Crosshair)
                .on_hover_text(tr("拖选波形可单独调节或删除一段。单击定位，双击试听。"));
            if response.clicked() || response.dragged(){
                w.row=i;
                w.selection=None;
                if let Some(pt)=response.interact_pointer_pos(){
                    cursor=time(pt.x);
                    if response.dragged(){
                        if let Some(begin)=ui.input(|s|s.pointer.press_origin()){
                            let t=time(begin.x);
                            let a=t.min(cursor).max(start);
                            let b=t.max(cursor).min(start+len);
                            if b-a>=0.01 {w.selection=Some((i,a,b));cursor=a;}
                        }
                    } else if let Some(edit)=w.arrangement.strip(i).ranges.iter().find(|e|cursor>=e.start+origin && cursor<e.end+origin && cursor>=start && cursor<start+len) {
                        w.selection=Some((i,(edit.start+origin).max(start),(edit.end+origin).min(start+len)));
                    }
                }
                play_now=response.double_clicked();
            }
            if let Some((_,a,b))=w.selection.filter(|s|s.0==i && w.row==i) {
                let region=Rect::from_min_max(pos2(x(a),r.top()+18.),pos2(x(b),r.bottom()-2.));
                lane.rect_filled(region,1.,theme::alpha(ICE,0.18));
                lane.rect_stroke(region,1.,Stroke::new(1.5_f32,ICE),StrokeKind::Inside);
            }
            if m{w.arrangement.strip(i).muted=!muted;w.row=i;}
            if s{
                w.row=i;
                song.solo_vocal=if !solo && i<2{Some(i==0)}else{None};
                w.extra_solo=if !solo && i>=2{Some(i-2)}else{None};
                if !solo{w.arrangement.strip(i).muted=false;}
                acts.push(Act::Studio);
            }
            for (pos,c) in [(Some(cursor),TEXT),(deck_play,theme::WARN)]{
                if let Some(t)=pos {lane.vline(x(t),r.y_range(),Stroke::new(1.5_f32,c));}
            }
        }
    });
    w.cursor=cursor;
    empty|=play_now;
    let row=w.row;
    let ink=hue(row);
    if let Some((_,a,b))=w.selection.filter(|s|s.0==row) {
        let origin=if row>=2 {
            let l=&w.arrangement.layers[row-2];
            l.start-l.offset
        }else{0.};
        let (begin,end)=if row>=2 {
            let layer=&w.arrangement.layers[row-2];
            (layer.start,layer.end())
        }else{(0.,extent)};
        let (from,to)=((a-origin).max(0.),b-origin);
        let s=w.arrangement.strip(row);
        let existing=s.ranges.iter().find(|e|e.start<=from+1e-6 && e.end>=to-1e-6);
        let mut db=existing.and_then(|e|e.gain).unwrap_or(0.);
        let muted=existing.is_some_and(|e|e.gain.is_none());
        let mut change=None;
        let mut clear=false;
        pane.horizontal_wrapped(|ui|{
            let (mut aa,mut bb)=(a,b);
            ui.colored_label(ink,format!("CH {:02}",row+1));
            let left=num(ui,"",&mut aa,begin,(b-0.01).max(begin),0.001," s");
            ui.colored_label(DIM,"–");
            let right=num(ui,"",&mut bb,aa+0.01,end.max(aa+0.01),0.001," s");
            if left || right { w.selection=Some((row,aa,bb)); w.cursor=aa; }
            if chip(ui,tr("删除选段"),muted,!muted){change=Some(None);}
            if chip(ui,tr("恢复选段"),false,s.ranges.iter().any(|e|e.start<to && e.end>from)){change=Some(Some(0.));}
            if chip(ui,"×",false,true){clear=true;}
        });
        if !ui.ctx().wants_keyboard_input() {
            if ui.input_mut(|i|i.consume_key(egui::Modifiers::NONE,egui::Key::Delete)){change=Some(None);}
            if ui.input_mut(|i|i.consume_key(egui::Modifiers::NONE,egui::Key::Escape)){clear=true;}
        }
        let label=if muted {tr("已静音，调整增益可恢复")}else{tr("选段增益")};
        if fader(&mut pane,label,&mut db,-60.,12.,0.,0.1,"dB",ink){change=Some(Some(db));}
        if let Some(gain)=change {
            if !s.edit_range(from,to,gain) {error=Some(ams_core::Error::Invalid(tr("选段编辑已达上限。").into()));}
        }
        if clear {w.selection=None;}
    } else {
    w.selection=None;
        let s=w.arrangement.strip(row);
        let value=s.at(cursor);
        let mut write=false;
        let mut remove=false;
        let selected=s.points.iter().position(|p|(p.time-cursor).abs()<0.005);
        pane.horizontal_wrapped(|ui|{
            ui.colored_label(ink,format!("{:02}  {}",row+1,tr("自动化")));
            for (i,key) in [tr("增益"),tr("声像"),tr("发送")].into_iter().enumerate(){
                if chip(ui,key,w.lane==i,true){w.lane=i;}
            }
            write=chip(ui,tr("写入点"),false,selected.is_some()||s.points.len()<MAX_POINTS);
            remove=chip(ui,tr("删除点"),false,selected.is_some());
        });
        let r=super::block(&mut pane,x1-x0+head,78.);
        let grid=Rect::from_min_max(pos2(x0,r.top()),r.max);
        let p=pane.painter().clone();
        p.rect_filled(r,8.,Color32::from_black_alpha(67));
        let a=w.lane;
        let fmt=match a{0=>format!("{:+.1} dB",value.db),1=>format!("{:+.2}",value.balance),_=>format!("{:.0} %",value.send)};
        p.text(r.min+vec2(11.,9.),Align2::LEFT_TOP,fmt,theme::bold(16.),ink);
        p.text(r.min+vec2(11.,32.),Align2::LEFT_TOP,format!("{}  /  {}",s.points.len(),MAX_POINTS),theme::sans(11.5),DIM);
        for (i,label) in ["‹","›"].into_iter().enumerate(){
            if small(&pane,("goto",i),Rect::from_min_size(r.min+vec2(10.+i as f32*36.,52.),vec2(31.,20.)),label,false,ink,if i==0{tr("上一点")}else{tr("下一点")}){
                let next=if i==0{s.points.iter().rev().find(|pt|pt.time<cursor-0.005)}else{s.points.iter().find(|pt|pt.time>cursor+0.005)};
                if let Some(pt)=next{w.cursor=pt.time;}
            }
        }
        let track=p.with_clip_rect(grid.intersect(pane.clip_rect()));
        for i in 0..=4{
            track.hline(grid.x_range(),grid.top()+6.+(grid.height()-12.)*i as f32/4.,Stroke::new(1.0_f32,theme::white(if i==2{40}else{15})));
            track.vline(x0+(x1-x0)*i as f32/4.,grid.y_range(),Stroke::new(1.0_f32,theme::white(22)));
        }
        let xy=|pt:&arrangement::Point|{
            let fraction=match a{0=>(pt.db+24.)/36.,1=>(pt.balance+1.)*0.5,_=>pt.send/100.};
            pos2(x(pt.time),grid.bottom()-6.-(grid.height()-12.)*fraction.clamp(0.,1.))
        };
        let mut previous=xy(&s.at(first));
        for pt in s.points.iter().filter(|pt|pt.time>=first && pt.time<=first+span) {
            let v=xy(pt);
            track.line_segment([previous,v],Stroke::new(1.6_f32,ink));
            previous=v;
        }
        track.line_segment([previous,xy(&s.at(first+span))],Stroke::new(1.6_f32,ink));
        let response=pane.interact(grid,pane.id().with("auto-curve"),Sense::click_and_drag()).on_hover_cursor(egui::CursorIcon::Crosshair);
        for (i,pt) in s.points.iter().enumerate(){
            let v=xy(pt);
            track.circle_filled(v,5.,Color32::from_rgb(10,24,48));
            track.circle_filled(v,if selected==Some(i){5.}else{3.5},if selected==Some(i){TEXT}else{ink});
        }
        track.vline(x(cursor),grid.y_range(),Stroke::new(1.0_f32,TEXT));
        if write{s.insert(value);}
        if remove{if let Some(i)=selected{s.points.remove(i);}}
        if let Some(pos)=response.interact_pointer_pos(){
            if response.drag_started() || response.clicked(){
                let at=pane.input(|i|i.pointer.press_origin()).unwrap_or(pos);
                w.drag_point=s.points.iter().position(|pt|xy(pt).distance(at)<10.);
                if let Some(i)=w.drag_point{w.cursor=s.points[i].time;}else{w.cursor=time(pos.x);}
            }
            if response.double_clicked() && w.drag_point.is_none() && s.points.len()<MAX_POINTS {
                let pt=s.at(time(pos.x));s.insert(pt);w.drag_point=s.points.iter().position(|pt|(pt.time-time(pos.x)).abs()<0.005);
            }
            if (response.dragged()||response.double_clicked()) && w.drag_point.is_some_and(|i|i<s.points.len()) {
                let i=w.drag_point.unwrap();
                let min=if i==0{0.}else{s.points[i-1].time+0.005};
                let max=s.points.get(i+1).map_or(extent,|pt|pt.time-0.005);
                let f=((grid.bottom()-6.-pos.y)/(grid.height()-12.)).clamp(0.,1.);
                let pt=&mut s.points[i];
                pt.time=time(pos.x).clamp(min,max.max(min));
                match a{0=>pt.db=(f*360.).round()/10.-24.,1=>pt.balance=(f*200.).round()/100.-1.,_=>pt.send=(f*100.).round()}
                w.cursor=pt.time;
            }
        }
        if response.drag_stopped(){w.drag_point=None;}
    }
    let mut ctl=child(ui,detail.shrink2(vec2(16.,13.)),"strip-controls");
    ctl.set_clip_rect(ctl.clip_rect().intersect(detail.shrink(5.)));
    let title=match row {0=>tr("人声轨"),1=>tr("伴奏轨"),_=>w.arrangement.layers[row-2].name.as_str()};
    section(&mut ctl,title,&format!("CH {:02}",row+1),ink);
    ctl.spacing_mut().item_spacing=vec2(5.,6.);
    ctl.horizontal_wrapped(|ui|{
        for (i,label) in [tr("混音"),"FX",tr("延迟返回")].into_iter().enumerate(){
            if chip(ui,label,w.inspector==i,true){w.inspector=i;}
        }
    });
    ctl.add_space(4.);
    let mut mix_changed=false;
    egui::ScrollArea::vertical().id_salt(("strip-details",row,w.inspector)).auto_shrink([false,false]).show(&mut ctl,|ui|{
        ui.spacing_mut().item_spacing=vec2(6.,5.);
        match w.inspector {
            0=>{
                if row==0{
                    mix_changed|=fader(ui,tr("音量"),&mut settings.vocal_trim_db,-12.,12.,0.,0.1,"dB",ink);
                    mix_changed|=fader(ui,tr("声像"),&mut settings.studio.vocal_pan,-1.,1.,0.,0.01,"LR",ink);
                }else if row==1{
                    mix_changed|=fader(ui,tr("音量"),&mut settings.studio.backing_db,-24.,12.,0.,0.1,"dB",ink);
                    mix_changed|=fader(ui,tr("声像"),&mut settings.studio.backing_pan,-1.,1.,0.,0.01,"LR",ink);
                }else{
                    let l=&mut w.arrangement.layers[row-2];
                    fader(ui,tr("音量"),&mut l.db,-60.,12.,0.,0.1,"dB",ink);
                    fader(ui,tr("声像"),&mut l.pan,-1.,1.,0.,0.01,"LR",ink);
                }
                fader(ui,tr("发送"),&mut w.arrangement.strip(row).send,0.,100.,0.,1.,"%",ink);
                ui.separator();
                if row>=2 {
                    let can=w.arrangement.layers.len()<MAX_LAYERS;
                    let l=&mut w.arrangement.layers[row-2];
                    let full=l.duration;
                    fader(ui,tr("片段增益"),&mut l.clip_gain,-60.,12.,0.,0.1,"dB",ink);
                    // Leave a gutter for the scrollbar at narrow inspector widths.
                    // Give timing fields stable edges even when digit counts change.
                    let col=((ui.available_width()-22.)*0.5).clamp(94.,160.);
                    egui::Grid::new(("clip-values",row)).num_columns(2).min_col_width(col).max_col_width(col).spacing(vec2(10.,5.)).show(ui,|ui|{
                        ui.spacing_mut().interact_size=vec2(col,26.);
                        num(ui,tr("起点"),&mut l.start,0.,(1800.-l.length).max(0.),0.01," s");ui.end_row();
                        num(ui,tr("源偏移"),&mut l.offset,0.,(full-0.01).max(0.),0.01," s");ui.end_row();
                        let max=(full-l.offset).min(1800.-l.start).max(0.01);
                        l.length=l.length.min(max);
                        num(ui,tr("长度"),&mut l.length,0.01,max,0.01," s");ui.end_row();
                        let (mut fade_in,mut fade_out)=l.fades();
                        let limit=10f64.min(l.length);
                        if num(ui,tr("淡入"),&mut fade_in,0.,limit,0.001," s"){
                            l.fade=fade_in;l.fade_out=Some(fade_out);l.power_in=false;
                        }
                        ui.end_row();
                        if num(ui,tr("淡出"),&mut fade_out,0.,limit,0.001," s"){
                            l.fade=fade_in;l.fade_out=Some(fade_out);l.power_out=false;
                        }
                        ui.end_row();
                    });
                    let cut=cursor-l.start;
                    let overlap=w.arrangement.overlap(row-2);
                    ui.horizontal_wrapped(|ui|{
                        if chip(ui,tr("等功率交叉淡化"),false,overlap.is_some()) {
                            w.arrangement.crossfade(row-2);
                        }
                        if let Some((a,b,len))=overlap {
                            ui.colored_label(ink,format!("{:02} → {:02}    {len:.3} s",a+3,b+3));
                        } else {
                            ui.label(egui::RichText::new(tr("与另一片段首尾重叠 0.01–10 秒")).size(11.).color(DIM));
                        }
                    });
                    ui.horizontal_wrapped(|ui|{
                        if chip(ui,tr("复制音轨"),false,can) {
                            let mut copy=w.arrangement.layers[row-2].clone();
                            copy.start=w.cursor.min(1800.-copy.length);
                            w.arrangement.layers.push(copy);
                            w.row=w.arrangement.layers.len()+1;
                        }else if chip(ui,tr("移除音轨"),false,true) {
                            w.arrangement.layers.remove(row-2);w.row=1;
                        }else if chip(ui,tr("分割音轨"),false,can && cut>=0.02 && cut<=w.arrangement.layers[row-2].length-0.02){
                            let l=&mut w.arrangement.layers[row-2];
                            let right=l.split(cut);
                            w.arrangement.layers.insert(row-1,right);w.row=row+1;
                        }
                    });
                }
                if row==w.row {
                    let strip=w.arrangement.strip(row);
                    section(ui,tr("自动化"),&format!("{:.3} s",w.cursor),ink);
                    let mut point=strip.at(w.cursor);
                    let mut changed=false;
                    match w.lane {
                        0=>changed|=fader(ui,tr("增益"),&mut point.db,-24.,12.,0.,0.1,"dB",ink),
                        1=>changed|=fader(ui,tr("声像"),&mut point.balance,-1.,1.,0.,0.01,"LR",ink),
                        _=>changed|=fader(ui,tr("发送"),&mut point.send,0.,100.,0.,1.,"%",ink)
                    }
                    if changed{strip.insert(point);}
                    section(ui,tr("插入效果"),&format!("{} / 8",strip.inserts.len()),ink);
                    ui.horizontal_wrapped(|ui|{
                        if chip(ui,"+ EQ",false,strip.inserts.len()<8){strip.inserts.push(Insert::Peak{hz:1800.,q:1.,db:3.});}
                        if chip(ui,tr("旁路"),strip.bypass,!strip.inserts.is_empty()){strip.bypass=!strip.bypass;}
                        if chip(ui,"FX ›",false,true){w.inspector=1;}
                    });
                }
            }
            1=>{
                let strip=w.arrangement.strip(row);
                ui.horizontal_wrapped(|ui|{
                    if chip(ui,tr("载入效果链"),false,true){
                        if let Some(path)=rfd::FileDialog::new().add_filter("Sonatina FX",&["json"]).pick_file(){
                            match arrangement::read_rack(&path){Ok(v)=>{strip.inserts=v;strip.bypass=false;},Err(e)=>error=Some(e)}
                        }
                    }
                    if chip(ui,tr("保存效果链"),false,!strip.inserts.is_empty()){
                        if let Some(path)=rfd::FileDialog::new().add_filter("Sonatina FX",&["json"]).set_file_name("Sonatina FX.json").save_file(){
                            if let Err(e)=ams_core::integrity::write_whole(&path,&serde_json::to_vec_pretty(&strip.inserts).unwrap()){error=Some(e.into());}
                        }
                    }
                    if chip(ui,tr("旁路"),strip.bypass,!strip.inserts.is_empty()){strip.bypass=!strip.bypass;}
                });
                ui.horizontal_wrapped(|ui|{
                    let space=strip.inserts.len()<8;
                    if chip(ui,"+ EQ",false,space){strip.inserts.push(Insert::Peak{hz:1800.,q:1.,db:3.});}
                    if chip(ui,"+ HPF",false,space){strip.inserts.push(Insert::LowCut{hz:90.});}
                    if chip(ui,"+ Drive",false,space){strip.inserts.push(Insert::Drive{db:6.});}
                    if chip(ui,"+ Width",false,space){strip.inserts.push(Insert::Width{percent:130.});}
                });
                let mut del=None;
                for (i,fx) in strip.inserts.iter_mut().enumerate(){
                    ui.push_id(i,|ui|{
                        ui.separator();
                        let name=match fx{Insert::Peak{..}=>"EQ",Insert::LowCut{..}=>"HPF",Insert::Drive{..}=>"Drive",Insert::Width{..}=>"Width"};
                        section(ui,name,&format!("FX {:02}",i+1),ink);
                        match fx{
                            Insert::Peak{hz,q,db}=>{fader(ui,"f",hz,20.,20000.,1800.,1.,"Hz",ink);fader(ui,"Q",q,0.15,12.,1.,0.01,"Q",ink);fader(ui,tr("增益"),db,-18.,18.,0.,0.1,"dB",ink);}
                            Insert::LowCut{hz}=>{fader(ui,"HPF",hz,20.,1000.,90.,1.,"Hz",ink);}
                            Insert::Drive{db}=>{fader(ui,"Drive",db,0.,24.,0.,0.1,"dB",ink);}
                            Insert::Width{percent}=>{fader(ui,"Width",percent,0.,200.,100.,1.,"%",ink);}
                        }
                        if chip(ui,tr("删除"),false,true){del=Some(i);}
                    });
                }
                if let Some(i)=del{strip.inserts.remove(i);}
            }
            _=>{
                let a=&mut w.arrangement;
                section(ui,tr("延迟返回"),"AUX 01",ink);
                fader(ui,tr("延迟"),&mut a.delay_ms,25.,1200.,215.,1.,"ms",ink);
                fader(ui,tr("反馈"),&mut a.feedback,0.,0.75,0.22,0.01,"F",ink);
                fader(ui,tr("音量"),&mut a.return_db,-60.,6.,-9.,0.1,"dB",ink);
                ui.separator();
                for i in 0..count {
                    fader(ui,&format!("CH {:02}   ·   {}",i+1,tr("发送")),&mut a.strip(i).send,0.,100.,0.,1.,"%",hue(i));
                }
            }
        }
        ui.add_space(8.);
    });
    if mix_changed {w.fader_dirty=true;}
    if w.fader_dirty && !ui.input(|i|i.pointer.primary_down()){acts.push(Act::Studio);w.fader_dirty=false;}
    if let Some(e)=error{return Err(e);}
    if empty{
        let at=w.cursor;
        if let Some(deck)=&song.preview {
            if w.span(deck.duration_secs()).is_some_and(|(a,b)|at<a||at>=b){w.looping=false;deck.set_loop(None)?;}
            deck.seek(at);deck.play();
        }else{
            if w.span(extent).is_some_and(|(a,b)|at<a||at>=b){w.looping=false;}
            acts.push(Act::PreviewAt(at));
        }
    }
    if before.layers.len()!=w.arrangement.layers.len(){w.extra_solo=None;w.selection=None;}
    if row>=2 && before.layers.get(row-2).zip(w.arrangement.layers.get(row-2)).is_some_and(|(a,b)|
        a.start!=b.start || a.length!=b.length || a.offset!=b.offset) { w.selection=None; }
    if let Some(redo)=history{
        w.extra_solo=None;
        w.selection=None;
        if let Some(snapshot)=if redo{w.redo.pop()}else{w.undo.pop()} {
            w.arrangement=snapshot;
            if let Err(e)=song.save_arrangement(){
                let old=std::mem::replace(&mut song.work.arrangement,before);
                if redo{song.work.redo.push(old)}else{song.work.undo.push(old)}
                return Err(e);
            }
            if redo{song.work.undo.push(before);}else{song.work.redo.push(before);}
            acts.push(Act::Studio);
        }
        return Ok(());
    }
    if file {
        if let Some(path)=rfd::FileDialog::new().add_filter(tr("音频"),crate::app::SONG_FILES).pick_file(){song.add_audio(path);}
    }
    if before!=song.work.arrangement && ui.input(|i|i.pointer.primary_down()){
        song.work.gesture.get_or_insert(before);
        return Ok(());
    }
    if !ui.input(|i|i.pointer.primary_down()){
        if let Some(old)=song.work.gesture.take(){before=old;}
    }
    commit(song,before,acts)
}
