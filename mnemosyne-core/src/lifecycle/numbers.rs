use super::*;

// Job and evidence digests use Python's sorted compact JSON, not the input lexemes.
// Keep integers exact; e.g. 1.00 and 1e-7 must serialize as 1.0 and 1e-07.
pub(super) fn normalize_numbers(value: &mut Value) -> WriteResult<()> {
    match value {
        Value::Object(map) => map.values_mut().try_for_each(normalize_numbers)?,
        Value::Array(items) => items.iter_mut().try_for_each(normalize_numbers)?,
        Value::Number(n) if n.as_str() == "-0" => *n = 0.into(),
        Value::Number(n) if n.as_str().contains(['.', 'e', 'E']) => {
            let f = n
                .as_f64()
                .ok_or_else(|| invalid("expected a finite JSON number"))?;
            let shortest = serde_json::Number::from_f64(f)
                .ok_or_else(|| invalid("expected a finite JSON number"))?;
            let raw = shortest.as_str();
            let scientific = if let Some((mantissa, exp)) = raw.split_once('e') {
                let exp = exp
                    .parse::<i32>()
                    .map_err(|_| invalid("invalid exponent"))?;
                format!("{mantissa}e{exp:+03}")
            } else if f != 0.0 && f.abs() < 1e-4 {
                let digits = raw.trim_start_matches('-').trim_start_matches("0.");
                let significant = digits.trim_start_matches('0');
                let exp = digits.len() - significant.len() + 1;
                let mut mantissa = significant.to_owned();
                if mantissa.len() > 1 {
                    mantissa.insert(1, '.');
                }
                format!("{}{mantissa}e-{exp:02}", if f < 0.0 { "-" } else { "" })
            } else {
                *n = shortest;
                return Ok(());
            };
            *n = scientific
                .parse()
                .map_err(|_| invalid("invalid JSON number"))?;
        }
        _ => (),
    }
    Ok(())
}
