#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

slint::include_modules!();

use serialport::SerialPort;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::mpsc::{self, Sender, Receiver};
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use lsl::{StreamInlet, Pullable, resolve_byprop};
use std::io::Write;
use single_instance::SingleInstance;
use slint::Model;

const BAUD_RATE: u32 = 115200;

fn main() -> Result<(), slint::PlatformError> {
    // 单例检查
    let instance = SingleInstance::new("seeg-marker-controller").unwrap();
    if !instance.is_single() {
        eprintln!("Application is already running!");
        std::process::exit(1);
    }

    let ui = AppWindow::new()?;

    // 创建通道用于LSL接收线程到串口发送线程的通信
    let (tx, rx): (Sender<u8>, Receiver<u8>) = mpsc::channel();

    // LSL线程控制（单线程：扫描+接收）
    let lsl_thread_handle: Rc<RefCell<Option<thread::JoinHandle<()>>>> = Rc::new(RefCell::new(None));
    let lsl_should_stop: Rc<RefCell<Option<Arc<AtomicBool>>>> = Rc::new(RefCell::new(None));

    // 串口发送线程 - 使用Arc<Mutex>共享串口对象
    let serial_port = Arc::new(Mutex::new(None::<Box<dyn SerialPort>>));
    let serial_port_clone_for_thread = serial_port.clone();

    thread::spawn(move || {
        println!("Serial sender thread started");
        loop {
            match rx.recv() {
                Ok(value) => {
                    let mut port_lock = serial_port_clone_for_thread.lock().unwrap();
                    let command = [0x36, value];
                    if let Some(ref mut port) = *port_lock {
                        // 检查待写入的字节数
                        match port.bytes_to_write() {
                            Ok(pending) if pending > 50 => {
                                println!("Warning: {} bytes pending in write buffer before sending", pending);
                            }
                            _ => {}
                        }

                        // 写入数据并计时
                        let start = std::time::Instant::now();
                        match port.write_all(&command) {
                            Ok(_) => {
                                let elapsed = start.elapsed();
                                println!("Sent command [0x36, 0x{:02X}] to serial port (took {:?})", value, elapsed);
                            }
                            Err(e) => {
                                let elapsed = start.elapsed();
                                println!("Failed to write [0x36, 0x{:02X}] after {:?}: {}", value, elapsed, e);

                                if e.kind() == std::io::ErrorKind::TimedOut {
                                    println!("  Device not responding - possible causes:");
                                    println!("  - Device receive buffer full");
                                    println!("  - Wrong baud rate (current: {})", BAUD_RATE);
                                    println!("  - Device not ready to receive");
                                }
                            }
                        }
                    } else {
                        println!("Serial port not connected, dropping value: {}", value);
                    }
                }
                Err(_) => {
                    println!("Serial sender thread channel closed");
                    break;
                }
            }
        }
    });

    // 获取串口列表
    let ports = get_serial_ports();
    let model = std::rc::Rc::new(slint::VecModel::from(ports));
    ui.set_serial_ports(model.clone().into());

    // 刷新串口列表
    let ui_weak = ui.as_weak();
    ui.on_refresh_ports(move || {
        let ui = ui_weak.unwrap();
        let ports = get_serial_ports();
        let model = std::rc::Rc::new(slint::VecModel::from(ports));
        ui.set_serial_ports(model.into());
    });

    // 连接串口
    let ui_weak = ui.as_weak();
    let serial_port_clone = serial_port.clone();
    ui.on_connect_port(move || {
        let ui = ui_weak.unwrap();
        let is_connected = ui.get_is_connected();

        if is_connected {
            // Disconnect
            println!("Disconnecting serial port");
            *serial_port_clone.lock().unwrap() = None;
            ui.set_is_connected(false);
        } else {
            // Connect to serial port
            let port_name = ui.get_selected_port();
            if !port_name.is_empty() {
                println!("Attempting to connect to serial port: {}", port_name);
                match connect_serial_port(&port_name.to_string()) {
                    Ok(port) => {
                        *serial_port_clone.lock().unwrap() = Some(port);
                        ui.set_is_connected(true);
                        println!("Serial port connected successfully");
                    }
                    Err(e) => {
                        println!("Failed to connect to serial port: {}", e);
                    }
                }
            } else {
                println!("Please select a serial port first");
            }
        }
    });

    // Clear LSL data handler
    let ui_weak = ui.as_weak();
    ui.on_clear_lsl_data(move || {
        let ui = ui_weak.unwrap();
        let empty_model = std::rc::Rc::new(slint::VecModel::<slint::SharedString>::default());
        ui.set_lsl_data_list(empty_model.into());
    });

    // LSL outlets scan handler
    let ui_weak = ui.as_weak();
    ui.on_scan_lsl_outlets(move || {
        let ui = ui_weak.unwrap();
        let stream_type = ui.get_lsl_stream_name().to_string();

        if stream_type.is_empty() {
            println!("Warning: Please enter an LSL stream type to scan");
            return;
        }

        println!("Scanning for LSL streams with type: {}", stream_type);

        // 扫描 LSL outlets
        match resolve_byprop("type", &stream_type, 10, 1.0) {
            Ok(results) => {
                println!("Found {} LSL outlets", results.len());
                let mut outlets_vec = Vec::new();

                for stream_info in results {
                    let outlet = LslOutlet {
                        name: stream_info.source_id().clone().into(),  // 使用 source_id 作为名称
                        r#type: "Markers".into(),  // 暂时硬编码类型
                        source_id: stream_info.source_id().into(),
                        selected: false,
                    };
                    outlets_vec.push(outlet);
                }

                let outlets_model = std::rc::Rc::new(slint::VecModel::from(outlets_vec));
                ui.set_lsl_outlets(outlets_model.into());
            }
            Err(e) => {
                println!("Error scanning LSL outlets: {:?}", e);
            }
        }
    });

    // Toggle outlet selection handler
    let ui_weak = ui.as_weak();
    ui.on_toggle_outlet_selection(move |index| {
        let ui = ui_weak.unwrap();
        let outlets_model = ui.get_lsl_outlets();

        if let Some(mut outlet) = outlets_model.row_data(index as usize) {
            outlet.selected = !outlet.selected;

            // 更新模型
            let count = outlets_model.row_count();
            let mut outlets_vec = Vec::new();
            for i in 0..count {
                if i == index as usize {
                    outlets_vec.push(outlet.clone());
                } else {
                    outlets_vec.push(outlets_model.row_data(i).unwrap());
                }
            }

            let new_model = std::rc::Rc::new(slint::VecModel::from(outlets_vec));
            ui.set_lsl_outlets(new_model.into());
        }
    });

    // LSL connection handler
    let ui_weak = ui.as_weak();
    let lsl_thread_clone = lsl_thread_handle.clone();
    let lsl_should_stop_clone = lsl_should_stop.clone();
    ui.on_connect_lsl(move || {
        let ui = ui_weak.unwrap();
        let is_connected = ui.get_lsl_connected();

        if is_connected {
            // Disconnect mode - stop LSL thread
            ui.set_lsl_connected(false);
            println!("Disconnecting LSL streams");

            // 设置停止标志
            if let Some(stop_flag) = lsl_should_stop_clone.borrow().as_ref() {
                stop_flag.store(true, Ordering::Relaxed);
            }

            // Stop LSL thread
            if let Some(handle) = lsl_thread_clone.borrow_mut().take() {
                handle.join().ok();
                println!("LSL thread stopped");
            }

            *lsl_should_stop_clone.borrow_mut() = None;
        } else {
            // Connect mode - validate and start LSL thread
            let stream_name = ui.get_lsl_stream_name().to_string();

            if stream_name.is_empty() {
                println!("Error: Please enter an LSL stream name");
                return;
            }

            println!("Starting LSL with stream name: {}", stream_name);

            // 清除历史记录
            let empty_model = std::rc::Rc::new(slint::VecModel::<slint::SharedString>::default());
            ui.set_lsl_data_list(empty_model.into());

            // 创建停止标志
            let stop_flag = Arc::new(AtomicBool::new(false));
            *lsl_should_stop_clone.borrow_mut() = Some(stop_flag.clone());

            // 单LSL线程: 扫描streams + 管理inlets + 接收数据
            let tx_clone = tx.clone();
            let ui_weak_for_lsl = ui.as_weak();
            let handle = thread::spawn(move || {
                println!("[LSL Thread] Started, monitoring for streams: {}", stream_name);

                // inlet列表: 存储(inlet, source_id)
                let mut inlets: Vec<(StreamInlet, String)> = Vec::new();
                // 记录已知的source_id
                let mut known_sources: std::collections::HashSet<String> = std::collections::HashSet::new();
                // 扫描计数器，每隔N个循环扫描一次
                let mut scan_counter = 0;
                const SCAN_INTERVAL: u32 = 50; // 每50次循环(约500ms)扫描一次

                loop {
                    // 检查停止标志
                    if stop_flag.load(Ordering::Relaxed) {
                        println!("[LSL Thread] Received stop signal");
                        break;
                    }

                    // 定期扫描新的LSL流
                    // 使用type搜索更精确（避免name="1"这种通用名称的冲突）
                    if scan_counter == 0 {
                        match resolve_byprop("type", &stream_name, 10, 0.1) {
                            Ok(results) if !results.is_empty() => {
                                for stream_info in results {
                                    let source_id = stream_info.source_id();

                                    // 检查是否是新的stream
                                    if !known_sources.contains(&source_id) {
                                        // 创建inlet
                                        match StreamInlet::new(&stream_info, 360, 0, true) {
                                            Ok(inlet) => {
                                                println!("[LSL Thread] Created inlet for source: {}", source_id);
                                                known_sources.insert(source_id.clone());
                                                inlets.push((inlet, source_id));
                                            }
                                            Err(e) => {
                                                println!("[LSL Thread] Failed to create inlet for {}: {:?}", source_id, e);
                                            }
                                        }
                                    }
                                }
                            }
                            Ok(_) => {
                                // 没找到流
                            }
                            Err(e) => {
                                println!("[LSL Thread] Resolve error: {:?}", e);
                            }
                        }
                    }
                    scan_counter = (scan_counter + 1) % SCAN_INTERVAL;

                    // 轮询所有inlet检测数据（使用0超时进行无阻塞检查）
                    for (inlet, source_id) in &inlets {
                        // Python端使用cf_int8，尝试接收i8类型
                        // 注意：LSL会自动转换类型，也可以用f32接收
                        let result: Result<(Vec<f32>, f64), _> = inlet.pull_sample(0.0);
                        match result {
                            Ok((sample, _timestamp)) => {
                                if sample.is_empty() {
                                    continue;
                                }
                                // Python端是int8，Rust接收为f32后转换为u8
                                let value = sample[0] as i8 as u8;
                                println!("[LSL Thread] Received value {} from source {}", value, source_id);

                                // 更新UI显示（FIFO方式，最多10条）
                                let timestamp = chrono::Local::now().format("%H:%M:%S%.3f").to_string();
                                let display_text = format!("[{}] Source: {} | Value: {}", timestamp, source_id, value);

                                let ui_weak_clone = ui_weak_for_lsl.clone();
                                slint::invoke_from_event_loop(move || {
                                    if let Some(ui) = ui_weak_clone.upgrade() {
                                        // 获取当前列表并转换为Vec
                                        let current_model = ui.get_lsl_data_list();
                                        let mut data_vec: Vec<slint::SharedString> = Vec::new();

                                        // 添加新数据到开头
                                        data_vec.push(slint::SharedString::from(display_text));

                                        // 复制现有数据（最多9条）
                                        let count = current_model.row_count();
                                        for i in 0..count.min(9) {
                                            data_vec.push(current_model.row_data(i).unwrap());
                                        }

                                        // 更新UI
                                        let new_model = std::rc::Rc::new(slint::VecModel::from(data_vec));
                                        ui.set_lsl_data_list(new_model.into());
                                    }
                                }).ok();

                                // 发送到串口线程
                                if let Err(e) = tx_clone.send(value) {
                                    println!("[LSL Thread] Failed to send to serial: {}", e);
                                    return; // 退出线程
                                }
                            }
                            Err(_) => {
                                // 没有数据或超时，继续下一个inlet
                            }
                        }
                    }

                    // 短暂休眠避免CPU过载
                    thread::sleep(std::time::Duration::from_millis(10));
                }

                println!("[LSL Thread] Stopped");
            });

            *lsl_thread_clone.borrow_mut() = Some(handle);
            ui.set_lsl_connected(true);
        }
    });

    ui.run()
}

fn get_serial_ports() -> Vec<slint::SharedString> {
    match serialport::available_ports() {
        Ok(ports) => {
            ports
                .iter()
                .map(|p| slint::SharedString::from(p.port_name.as_str()))
                .collect()
        }
        Err(_) => vec![],
    }
}

fn connect_serial_port(port_name: &str) -> Result<Box<dyn SerialPort>, serialport::Error> {
    let port = serialport::new(port_name, BAUD_RATE)
        .timeout(std::time::Duration::from_millis(100))  // 缩短写入超时
        .data_bits(serialport::DataBits::Eight)
        .stop_bits(serialport::StopBits::One)
        .parity(serialport::Parity::None)
        .flow_control(serialport::FlowControl::None)
        .open()?;

    println!("Serial port configuration:");
    println!("  Baud rate: {}", BAUD_RATE);
    println!("  Data bits: 8");
    println!("  Stop bits: 1");
    println!("  Parity: None");
    println!("  Flow control: None");
    println!("  Timeout: 100ms");

    Ok(port)
}

