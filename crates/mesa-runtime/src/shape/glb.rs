//! Writes a painted shape as a .glb file (glTF 2.0).

use image::codecs::jpeg::JpegEncoder;
use serde_json::json;

use super::paint::Painted;

const QUALITY: u8 = 92;
const VERTICES: u32 = 34962;
const INDICES: u32 = 34963;
const FLOAT: u32 = 5126;
const NUMBER: u32 = 5125;

pub fn write(shape: &Painted) -> Result<Vec<u8>, String> {
    let mut data = Vec::new();
    let mut views = Vec::new();
    let mut add = |bytes: Vec<u8>, target: Option<u32>| {
        let mut view = json!({"buffer": 0, "byteOffset": data.len(), "byteLength": bytes.len()});
        if let Some(target) = target {
            view["target"] = json!(target);
        }
        views.push(view);
        data.extend(bytes);
        // Each part begins at a multiple of four.
        data.resize(data.len().next_multiple_of(4), 0);
    };
    let floats =
        |values: &mut dyn Iterator<Item = f32>| values.flat_map(f32::to_le_bytes).collect();
    add(
        floats(&mut shape.points.iter().flatten().copied()),
        Some(VERTICES),
    );
    add(
        floats(&mut shape.normals.iter().flatten().copied()),
        Some(VERTICES),
    );
    add(
        floats(&mut shape.places.iter().flatten().copied()),
        Some(VERTICES),
    );
    let corners = shape.faces.iter().flatten();
    add(
        corners.flat_map(|corner| corner.to_le_bytes()).collect(),
        Some(INDICES),
    );
    let mut painting = Vec::new();
    JpegEncoder::new_with_quality(&mut painting, QUALITY)
        .encode_image(&shape.painting)
        .map_err(|err| err.to_string())?;
    add(painting, None);

    let end = |low: bool| {
        [0, 1, 2].map(|axis| {
            let values = shape.points.iter().map(|point| point[axis]);
            match low {
                true => values.fold(f32::INFINITY, f32::min),
                false => values.fold(f32::NEG_INFINITY, f32::max),
            }
        })
    };
    let count = shape.points.len();
    let about = json!({
        "asset": {"version": "2.0", "generator": "Mesa"},
        "scene": 0,
        "scenes": [{"nodes": [0]}],
        "nodes": [{"mesh": 0, "name": "shape"}],
        "meshes": [{"primitives": [{
            "attributes": {"POSITION": 0, "NORMAL": 1, "TEXCOORD_0": 2},
            "indices": 3,
            "material": 0,
        }]}],
        "materials": [{
            "name": "painting",
            "pbrMetallicRoughness": {
                "baseColorTexture": {"index": 0},
                "metallicFactor": 0.0,
                "roughnessFactor": 1.0,
            },
        }],
        "textures": [{"source": 0, "sampler": 0}],
        "samplers": [{"magFilter": 9729, "minFilter": 9729, "wrapS": 33071, "wrapT": 33071}],
        "images": [{"bufferView": 4, "mimeType": "image/jpeg"}],
        "accessors": [
            {"bufferView": 0, "componentType": FLOAT, "count": count, "type": "VEC3",
             "min": end(true), "max": end(false)},
            {"bufferView": 1, "componentType": FLOAT, "count": count, "type": "VEC3"},
            {"bufferView": 2, "componentType": FLOAT, "count": count, "type": "VEC2"},
            {"bufferView": 3, "componentType": NUMBER, "count": shape.faces.len() * 3,
             "type": "SCALAR"},
        ],
        "bufferViews": views,
        "buffers": [{"byteLength": data.len()}],
    });
    let mut about = serde_json::to_vec(&about).map_err(|err| err.to_string())?;
    about.resize(about.len().next_multiple_of(4), b' ');

    let mut file = Vec::with_capacity(about.len() + data.len() + 28);
    let mut number = |value: usize| file.extend((value as u32).to_le_bytes());
    number(0x4654_6C67);
    number(2);
    number(28 + about.len() + data.len());
    number(about.len());
    number(0x4E4F_534A);
    file.extend(&about);
    file.extend((data.len() as u32).to_le_bytes());
    file.extend(0x004E_4942_u32.to_le_bytes());
    file.extend(data);
    Ok(file)
}
