# examples/u16.py — enteros de 16 bits (u16, 0..65535)
#
# Un literal mayor que 255 declara una variable u16, y
# sensor.read_u16() devuelve la lectura completa del ADC
# (10 bits, 0..1023) en vez de los 8 bits de .read().
#
# Potenciómetro en RA0: el LED de RB0 enciende cuando la
# lectura pasa de la mitad (512). El contador u16 cuenta
# muestras y cada 1000 alterna el LED de RB1 como latido:
# contar hasta 1000 no cabe en un u8.
from machine import ADC, Pin
import time

sensor = ADC(Pin("RA0"))
led = Pin("RB0", Pin.OUT)
latido = Pin("RB1", Pin.OUT)

contador = u16(0)

while True:
    valor = sensor.read_u16()  # 0..1023, variable u16
    if valor > 512:
        led.on()
    else:
        led.off()

    contador += 1
    if contador >= 1000:
        contador = 0
        latido.toggle()

    time.sleep_ms(10)
