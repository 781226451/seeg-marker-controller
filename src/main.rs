slint::include_modules!();

use serialport::SerialPort;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::mpsc::{self, Sender, Receiver};
use std::sync::{Arc, Mutex};
use std::thread;
use std::net::UdpSocket;
use std::io::Write;

#[cfg(windows)]
use windows::Win32::System::Threading::{CreateMutexW, INFINITE};
#[cfg(windows)]
use windows::Win32::Foundation::{WAIT_OBJECT_0, GetLastError, ERROR_ALREADY_EXISTS};
#[cfg(windows)]
use windows::core::PWSTR;

const BAUD_RATE: u32 = 115200;
const APP_MUTEX_NAME: &str = "Global\\SeegMarkerControllerSingleInstance";

fn main() -> Result<(), slint::PlatformError> {
    // 单例检查
    #[cfg(windows)]
    {
        if !acquire_single_instance() {
            eprintln!("Application is already running!");
            std::process::exit(1);
        }
    }

    let ui = AppWindow::new()?;

    // 创建通道用于UDP接收线程到串口发送线程的通信
    let (tx, rx): (Sender<u8>, Receiver<u8>) = mpsc::channel();

    // UDP接收线程控制
    let udp_thread_handle: Rc<RefCell<Option<thread::JoinHandle<()>>>> = Rc::new(RefCell::new(None));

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

    // UDP configuration confirmation
    let ui_weak = ui.as_weak();
    let udp_thread_handle_clone = udp_thread_handle.clone();
    ui.on_confirm_udp(move || {
        let ui = ui_weak.unwrap();
        let is_confirmed = ui.get_udp_confirmed();

        if is_confirmed {
            // Edit mode - enable editing and stop UDP thread
            ui.set_udp_confirmed(false);
            println!("UDP configuration edit mode enabled");

            // Stop the UDP receiver thread if running
            if let Some(handle) = udp_thread_handle_clone.borrow_mut().take() {
                drop(handle); // Thread will stop when socket operation times out
                println!("UDP receiver thread stopped");
            }
        } else {
            // Confirm mode - validate and lock
            let ip = ui.get_udp_ip().to_string();
            let port = ui.get_udp_port().to_string();

            println!("UDP Configuration - IP: {}, Port: {}", ip, port);

            // Validate IP address
            if !validate_ip_address(&ip) {
                println!("Error: Invalid IP address format. Please enter a valid IPv4 address (e.g., 192.168.1.1)");
                return;
            }

            // Validate port number
            match validate_port(&port) {
                Ok(port_num) => {
                    println!("UDP configuration successful: {}:{}", ip, port_num);

                    // Start UDP receiver thread
                    let bind_addr = format!("{}:{}", ip, port_num);
                    let tx_clone = tx.clone();

                    match UdpSocket::bind(&bind_addr) {
                        Ok(socket) => {
                            println!("UDP socket bound to {}", bind_addr);
                            socket.set_read_timeout(Some(std::time::Duration::from_secs(1))).ok();

                            let handle = thread::spawn(move || {
                                println!("UDP receiver thread started");
                                let mut buf = [0u8; 1];

                                loop {
                                    match socket.recv_from(&mut buf) {
                                        Ok((size, src)) => {
                                            if size > 0 {
                                                let value = buf[0];
                                                println!("Received UDP value {} from {}", value, src);
                                                if let Err(e) = tx_clone.send(value) {
                                                    println!("Failed to send value through channel: {}", e);
                                                    break;
                                                }
                                            }
                                        }
                                        Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock ||
                                                      e.kind() == std::io::ErrorKind::TimedOut => {
                                            // Timeout, continue loop
                                            continue;
                                        }
                                        Err(e) => {
                                            println!("UDP receive error: {}", e);
                                            break;
                                        }
                                    }
                                }
                                println!("UDP receiver thread stopped");
                            });

                            *udp_thread_handle_clone.borrow_mut() = Some(handle);
                            ui.set_udp_confirmed(true);
                        }
                        Err(e) => {
                            println!("Error: Failed to bind UDP socket: {}", e);
                        }
                    }
                }
                Err(e) => {
                    println!("Error: {}", e);
                }
            }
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
    let mut port = serialport::new(port_name, BAUD_RATE)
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

fn validate_ip_address(ip: &str) -> bool {
    let parts: Vec<&str> = ip.split('.').collect();

    if parts.len() != 4 {
        return false;
    }

    for part in parts {
        if let Ok(num) = part.parse::<u16>() {
            if num > 255 {
                return false;
            }
        } else {
            return false;
        }
    }

    true
}

fn validate_port(port: &str) -> Result<u16, String> {
    match port.parse::<u16>() {
        Ok(port_num) => {
            if port_num == 0 {
                Err("Port number must be between 1 and 65535".to_string())
            } else {
                Ok(port_num)
            }
        }
        Err(_) => Err("Invalid port number format".to_string())
    }
}

#[cfg(windows)]
fn acquire_single_instance() -> bool {
    unsafe {
        // 转换字符串为 UTF-16
        let mut mutex_name: Vec<u16> = APP_MUTEX_NAME.encode_utf16().collect();
        mutex_name.push(0); // null terminator

        let mutex = CreateMutexW(
            None,
            true, // initial owner
            PWSTR(mutex_name.as_mut_ptr())
        );

        match mutex {
            Ok(_handle) => {
                // 检查是否是因为已存在而失败
                let error = GetLastError();
                if error == ERROR_ALREADY_EXISTS {
                    println!("Mutex already exists - another instance is running");
                    return false;
                }
                // 成功创建互斥锁,这是第一个实例
                println!("Single instance mutex acquired");
                // 注意: handle 会在程序退出时自动释放
                std::mem::forget(_handle); // 保持 mutex 直到程序结束
                true
            }
            Err(e) => {
                eprintln!("Failed to create mutex: {:?}", e);
                false
            }
        }
    }
}
