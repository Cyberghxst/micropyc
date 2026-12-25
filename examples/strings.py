# Strings de tamaño fijo: cada carácter es un código u8 en RAM.
# Aquí un comando simulado ("on"/"off") enciende o apaga un LED
# comparando el string completo, y luego se recorre un mensaje
# carácter por carácter parpadeando otro LED. Cuando exista
# UART/print, estos mismos strings podrán enviarse por serial.
from machine import Pin
import time

led = Pin("RB0", Pin.OUT)
piloto = Pin("RB1", Pin.OUT)

comando = "on "           # simula un comando recibido
                          # (con espacio: mismo tamaño que "off")
mensaje = "ho" + "la"     # concatenación al compilar: "hola"
saludo = mensaje + "!"    # string nuevo, de otro tamaño: "hola!"

while True:
    if comando == "on ":
        led.on()
    elif comando == "off":
        led.off()

    # Recorre los códigos de "hola!": un parpadeo por carácter,
    # más largo si el carácter es una vocal (código de 'a'/'o').
    for c in saludo:
        piloto.on()
        if c == ord("a") or c == ord("o"):
            time.sleep_ms(400)
        else:
            time.sleep_ms(150)
        piloto.off()
        time.sleep_ms(150)

    # Alterna el comando reasignando el string entero del mismo
    # tamaño ("on " lleva un espacio para medir igual que "off").
    if comando == "on ":
        comando = "off"
    else:
        comando = "on "
